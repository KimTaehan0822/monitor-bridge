//! The game PC's links, one per receiving PC: which PC each is, how each is doing, and the PC list for new builds.
//! `links` and `slots` are leaf locks: taken briefly, never together, never while calling out.

use super::{fire, lock, with_state, Shared};
use mb_core::log;
use mb_core::net::peer_connection::PeerConnection;
use mb_core::peers::Peer;
use mb_core::protocol::messages::{Message, PcEntry};
use std::collections::HashSet;
use std::sync::Arc;

/// One PC's line in the settings window's PC table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PcStatus {
    Connected,
    WrongPassword,
    ModeMismatch,
    NoAnswer,
    /// Its `pc_id` (Windows computer name, the layout key) is taken by another PC: not connected.
    DuplicateName,
}

/// One live connection to a receiving PC.
pub(super) struct HostLink {
    pub address: String,
    pub conn: Arc<PeerConnection>,
    /// From `PeerName` or the first `MonitorList`; `None` until then.
    pub pc_id: Option<String>,
    /// From its first `Hello`.
    pub build: Option<String>,
    /// It sent `PeerName`, so it knows the PC list; an older build sends `Hello` without it.
    pub new_build: bool,
}

/// One PC of the config, connected or not.
pub(super) struct PcSlot {
    pub peer: Peer,
    pub status: PcStatus,
    /// The `pc_id` it had this run, kept while it is away (for the PC table).
    pub pc_id: Option<String>,
    pub old_notified: bool,
}

/// The config's PCs without a second entry for an endpoint already listed (an older build's edit can do that),
/// so no receiver gets two links that keep replacing each other.
pub(super) fn dedup(peers: Vec<Peer>, port: u16) -> Vec<Peer> {
    let mut seen = HashSet::new();
    peers.into_iter().filter(|p| seen.insert(p.endpoint(port))).collect()
}

/// What `name_link` did.
#[derive(PartialEq)]
pub(super) enum Named {
    Refused,
    Already,
    New,
}

impl Shared {
    pub(super) fn set_pc_status(&self, idx: usize, s: PcStatus) {
        if let Some(slot) = lock(&self.slots).get_mut(idx) {
            slot.status = s;
        }
    }

    pub(super) fn pc_status(&self, idx: usize) -> Option<PcStatus> {
        lock(&self.slots).get(idx).map(|s| s.status)
    }

    /// Handshake done or link ended: a refused duplicate keeps saying so until it gets in.
    pub(super) fn set_pc_status_unless_duplicate(&self, idx: usize, s: PcStatus) {
        if let Some(slot) = lock(&self.slots).get_mut(idx).filter(|slot| slot.status != PcStatus::DuplicateName) {
            slot.status = s;
        }
    }

    /// "서브컴퓨터" in notices: unchanged with one receiving PC, that PC's name with more.
    pub(super) fn pc_word(&self, idx: usize) -> String {
        self.pc_name(idx).unwrap_or_else(|| "서브컴퓨터".into())
    }

    /// That PC's name with two receiving PCs or more; `None` with one (the notice says "서브컴퓨터").
    pub(super) fn pc_name(&self, idx: usize) -> Option<String> {
        let slots = lock(&self.slots);
        slots.get(idx).filter(|_| slots.len() >= 2).map(|s| s.peer.name.clone())
    }

    pub(super) fn add_link(&self, idx: usize, conn: Arc<PeerConnection>) {
        let address = lock(&self.slots).get(idx).map(|s| s.peer.address.clone()).unwrap_or_default();
        lock(&self.links).push(HostLink { address, conn, pc_id: None, build: None, new_build: false });
    }

    /// Takes the link out; its `pc_id` if it had one.
    pub(super) fn remove_link(&self, conn: &Arc<PeerConnection>) -> Option<String> {
        let mut links = lock(&self.links);
        let i = links.iter().position(|l| Arc::ptr_eq(&l.conn, conn))?;
        links.remove(i).pc_id
    }

    pub(super) fn link_pc_id(&self, conn: &Arc<PeerConnection>) -> Option<String> {
        lock(&self.links).iter().find(|l| Arc::ptr_eq(&l.conn, conn)).and_then(|l| l.pc_id.clone())
    }

    /// Gives the link its `pc_id`. A `pc_id` this PC or another link already has is refused: the link is closed.
    pub(super) fn name_link(self: &Arc<Self>, idx: usize, conn: &Arc<PeerConnection>, pc_id: &str) -> Named {
        let (taken, address) = {
            let mut links = lock(&self.links);
            let Some(i) = links.iter().position(|l| Arc::ptr_eq(&l.conn, conn)) else { return Named::Refused };
            if links[i].pc_id.is_some() {
                return Named::Already;
            }
            let taken = pc_id == self.pc_id || links.iter().any(|l| l.pc_id.as_deref() == Some(pc_id));
            if !taken {
                links[i].pc_id = Some(pc_id.into());
            }
            (taken, links[i].address.clone())
        };
        if taken {
            if self.pc_status(idx) != Some(PcStatus::DuplicateName) {
                // Tried again every minute: logged once, until it changes.
                log::info(&format!("{address} is named {pc_id} like another PC; not connecting it, trying again every minute"));
            }
            self.set_pc_status(idx, PcStatus::DuplicateName);
            conn.close();
            return Named::Refused;
        }
        if let Some(slot) = lock(&self.slots).get_mut(idx) {
            slot.pc_id = Some(pc_id.into());
            slot.status = PcStatus::Connected;
        }
        let (c, id) = (conn.clone(), pc_id.to_string());
        self.invoke(move || with_state(|s| s.on_link(idx, id, c)));
        self.status(self.host_status());
        self.send_pc_list(); // new builds learn the new PC
        Named::New
    }

    pub(super) fn on_peer_name(self: &Arc<Self>, idx: usize, conn: &Arc<PeerConnection>, pc_id: &str) {
        if let Some(l) = lock(&self.links).iter_mut().find(|l| Arc::ptr_eq(&l.conn, conn)) {
            l.new_build = true;
        }
        if self.name_link(idx, conn, pc_id) == Named::Already {
            self.send_pc_list(); // named by its monitor list first, before it said it knows the list
        }
    }

    /// The first `Hello` on a link without `PeerName` before it is an older build: say so once per PC.
    pub(super) fn on_hello(&self, idx: usize, conn: &Arc<PeerConnection>, build: &str) {
        let older = {
            let mut links = lock(&self.links);
            let Some(l) = links.iter_mut().find(|l| Arc::ptr_eq(&l.conn, conn)) else { return };
            let first = l.build.is_none();
            l.build = Some(build.into());
            first && !l.new_build
        };
        if !older {
            return;
        }
        log::info(&format!("PC {idx} runs an older build ({build}): no PC list"));
        // With one receiving PC there is no PC list to miss: no notice, as in 0.8.0.
        let name = {
            let mut slots = lock(&self.slots);
            let many = slots.len() >= 2;
            slots.get_mut(idx).filter(|s| many && !s.old_notified).map(|s| {
                s.old_notified = true;
                s.peer.name.clone()
            })
        };
        if let Some(name) = name {
            (self.notify)(&format!("{name}: 예전 버전이라 PC 이름 표시와 다른 PC와의 파일 직접 전송이 안 돼요. 키보드·마우스와 복사는 돼요."));
        }
    }

    /// The game PC, then every PC connected now (named), in table order; to the links of new builds. Sent again
    /// when a PC joins or leaves, so receivers never try a PC that is off.
    pub(super) fn send_pc_list(&self) {
        let port = u16::try_from(self.cfg.port).unwrap_or_default();
        let (named, conns): (Vec<String>, Vec<_>) = {
            let links = lock(&self.links);
            let named = links.iter().filter_map(|l| l.pc_id.clone()).collect();
            (named, links.iter().filter(|l| l.new_build && l.pc_id.is_some()).map(|l| l.conn.clone()).collect())
        };
        let list: Vec<PcEntry> = {
            let slots = lock(&self.slots);
            let me = PcEntry { pc_id: self.pc_id.clone(), name: self.cfg.own_name(), hotkey: String::new(), address: String::new() };
            let pcs = slots.iter().filter_map(|s| {
                let pc_id = s.pc_id.clone().filter(|id| named.contains(id))?;
                Some(PcEntry { pc_id, name: s.peer.name.clone(), hotkey: s.peer.hotkey.clone(), address: s.peer.endpoint(port).0 })
            });
            std::iter::once(me).chain(pcs).take(8).collect() // the decoder refuses more than 8
        };
        for c in conns {
            let _ = c.send(Message::PcList(list.clone()));
        }
        fire(&self.on_pc_list, list);
    }
}
