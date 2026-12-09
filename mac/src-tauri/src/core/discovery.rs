//! Bonjour advertisement of `_clipsync._tcp.local.`.

use std::net::IpAddr;
use std::sync::Mutex;

use anyhow::{Context, Result};
use mdns_sd::{ServiceDaemon, ServiceInfo};

pub const SERVICE_TYPE: &str = "_clipsync._tcp.local.";

pub struct Discovery {
    daemon: ServiceDaemon,
    state: Mutex<Advert>,
}

#[derive(Clone)]
struct Advert {
    id: String,
    name: String,
    port: u16,
    fullname: Option<String>,
}

impl Discovery {
    pub fn start(id: &str, name: &str, port: u16) -> Result<Self> {
        let daemon = ServiceDaemon::new().context("starting mDNS daemon")?;
        // Default is a 5 s interface poll; 30 s is plenty and wakes us 6× less.
        let _ = daemon.set_ip_check_interval(30);
        let me = Self {
            daemon,
            state: Mutex::new(Advert { id: id.into(), name: name.into(), port, fullname: None }),
        };
        me.register()?;
        Ok(me)
    }

    fn register(&self) -> Result<()> {
        let mut st = self.state.lock().unwrap();
        let info = build_info(&st.id, &st.name, st.port)?;
        st.fullname = Some(info.get_fullname().to_owned());
        self.daemon.register(info).context("registering mDNS service")?;
        tracing::info!(port = st.port, "advertising {SERVICE_TYPE}");
        Ok(())
    }

    /// Re-announce, e.g. after wake or a network change.
    pub fn reregister(&self) -> Result<()> {
        if let Some(full) = self.state.lock().unwrap().fullname.take() {
            let _ = self.daemon.unregister(&full);
        }
        self.register()
    }

    pub fn rename(&self, name: &str) -> Result<()> {
        self.state.lock().unwrap().name = name.into();
        self.reregister()
    }

    pub fn shutdown(&self) {
        if let Some(full) = self.state.lock().unwrap().fullname.take() {
            if let Ok(rx) = self.daemon.unregister(&full) {
                // Let the goodbye packet go out.
                let _ = rx.recv_timeout(std::time::Duration::from_millis(500));
            }
        }
        let _ = self.daemon.shutdown();
    }
}

pub fn local_ipv4s() -> Vec<IpAddr> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| !i.is_loopback())
        .map(|i| i.ip())
        .filter(|ip| ip.is_ipv4())
        .collect()
}

/// The address to put in the pairing QR: Wi-Fi/Ethernet (`en*`) private IPv4
/// first, then any private IPv4, then anything non-loopback.
pub fn primary_ipv4() -> Option<IpAddr> {
    let ifs: Vec<_> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| !i.is_loopback() && i.ip().is_ipv4())
        .collect();
    let private = |ip: &IpAddr| matches!(ip, IpAddr::V4(v4) if v4.is_private());
    ifs.iter()
        .find(|i| i.name.starts_with("en") && private(&i.ip()))
        .or_else(|| ifs.iter().find(|i| private(&i.ip())))
        .or_else(|| ifs.first())
        .map(|i| i.ip())
}

/// This Mac's IPv6 link-local address on Wi-Fi/Ethernet (`en*`), for the
/// pairing QR's `h6`. Link-local works on any shared network, even when
/// IPv4 between devices doesn't. Sent without a zone: the phone adds its own
/// Wi-Fi interface.
pub fn primary_ipv6_link_local() -> Option<std::net::Ipv6Addr> {
    if_addrs::get_if_addrs().unwrap_or_default().into_iter().find_map(|i| match i.ip() {
        IpAddr::V6(v6) if i.name.starts_with("en") && v6.segments()[0] & 0xffc0 == 0xfe80 => Some(v6),
        _ => None,
    })
}

fn mdns_hostname() -> String {
    let raw = hostname::get().ok().and_then(|h| h.into_string().ok()).unwrap_or_else(|| "clipsync".into());
    let base = raw.trim_end_matches('.').trim_end_matches(".local");
    let clean: String = base.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' }).collect();
    format!("{clean}.local.")
}

fn build_info(id: &str, name: &str, port: u16) -> Result<ServiceInfo> {
    let ips = local_ipv4s();
    let props = [("id", id), ("n", name), ("v", "1")];
    Ok(ServiceInfo::new(SERVICE_TYPE, name, &mdns_hostname(), &ips[..], port, &props[..])
        .context("building mDNS service info")?
        .enable_addr_auto())
}
