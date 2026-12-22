//! Peer list for the multi-PC step. For now the config holds one receiver address, so there is at most one peer.

use crate::config::app_config::AppConfig;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub name: String,
    pub address: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peers(pub Vec<Peer>);

impl Peers {
    pub fn from_config(config: &AppConfig) -> Peers {
        if config.receiver_address.is_empty() {
            return Peers(Vec::new());
        }
        Peers(vec![Peer { name: "송출컴".into(), address: config.receiver_address.clone() }])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_receiver_becomes_one_peer() {
        let mut c = AppConfig::default();
        c.receiver_address = "172.30.1.5".into();
        assert_eq!(Peers::from_config(&c).0, vec![Peer { name: "송출컴".into(), address: "172.30.1.5".into() }]);
    }

    #[test]
    fn no_address_no_peers() {
        assert!(Peers::from_config(&AppConfig::default()).0.is_empty());
    }
}
