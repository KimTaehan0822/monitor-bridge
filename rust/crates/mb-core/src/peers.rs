//! The receiving PCs from the config, in the order the game PC connects to them.

use crate::config::app_config::AppConfig;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub name: String,
    pub address: String,
    pub hotkey: String,
}

impl Peer {
    /// Host and port to connect to: `host:port` or `[v6]:port`, else `default_port`.
    pub fn endpoint(&self, default_port: u16) -> (String, u16) {
        let address = self.address.trim();
        if let Some((host, port)) = address.rsplit_once(':') {
            if let (true, Ok(port)) = (!host.contains(':') || host.ends_with(']'), port.parse()) {
                return (host.trim_matches(['[', ']']).into(), port);
            }
        }
        (address.into(), default_port)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peers(pub Vec<Peer>);

impl Peers {
    pub fn from_config(config: &AppConfig) -> Peers {
        let pcs = config.pcs.iter().filter(|p| !p.address.trim().is_empty());
        Peers(pcs.map(|p| Peer { name: p.name.clone(), address: p.address.clone(), hotkey: p.hotkey.clone() }).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::app_config::PcConfig;

    fn peer(name: &str, address: &str, hotkey: &str) -> Peer {
        Peer { name: name.into(), address: address.into(), hotkey: hotkey.into() }
    }

    #[test]
    fn pcs_become_peers_in_order() {
        let pc = |n: &str, a: &str, h: &str| PcConfig { name: n.into(), address: a.into(), hotkey: h.into() };
        let mut c = AppConfig::default();
        c.pcs = vec![pc("b", "172.30.1.9", "F9"), pc("a", "172.30.1.5", "")];
        assert_eq!(Peers::from_config(&c).0, vec![peer("b", "172.30.1.9", "F9"), peer("a", "172.30.1.5", "")]);
    }

    #[test]
    fn no_address_no_peers() {
        assert!(Peers::from_config(&AppConfig::default()).0.is_empty());
    }

    #[test]
    fn endpoint_parses_port() {
        let ep = |a: &str| peer("x", a, "").endpoint(24850);
        assert_eq!(ep("127.0.0.1:24860"), ("127.0.0.1".into(), 24860));
        assert_eq!(ep("pc3"), ("pc3".into(), 24850));
        assert_eq!(ep(" pc3:1 "), ("pc3".into(), 1));
        assert_eq!(ep("fe80::1"), ("fe80::1".into(), 24850)); // bare IPv6: the last group is not a port
        assert_eq!(ep("[fe80::1]:5"), ("fe80::1".into(), 5));
    }
}
