use anyhow::{Context, Result};
use std::net::Ipv4Addr;

pub struct Network {
    pub interface: Option<String>,
    pub bind_address: Ipv4Addr,
}

impl Network {
    pub fn resolve(interface: Option<String>) -> Result<Self> {
        let bind_address = match &interface {
            Some(name) => if_addrs::get_if_addrs()
                .context("enumerate network interfaces")?
                .into_iter()
                .filter(|entry| &entry.name == name)
                .find_map(|entry| match entry.ip() {
                    std::net::IpAddr::V4(ip) => Some(ip),
                    std::net::IpAddr::V6(_) => None,
                })
                .with_context(|| {
                    format!("interface {name} has no IPv4 address")
                })?,
            None => Ipv4Addr::UNSPECIFIED,
        };
        Ok(Self {
            interface,
            bind_address,
        })
    }
}

pub fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "wfas-server".to_owned())
}
