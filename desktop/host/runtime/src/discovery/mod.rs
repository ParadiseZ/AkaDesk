use crate::generated::v1::{DeviceIdentity, DevicePresence, PlatformKind};
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::time::{Duration, Instant};

pub const AKADESK_SERVICE_TYPE: &str = "_akadesk._tcp.local.";

pub fn browse_presence(timeout: Duration, self_device_id: &str) -> io::Result<Vec<DevicePresence>> {
    let daemon = ServiceDaemon::new().map_err(to_io_error)?;
    let receiver = daemon.browse(AKADESK_SERVICE_TYPE).map_err(to_io_error)?;
    let deadline = Instant::now() + timeout.clamp(Duration::from_millis(200), Duration::from_secs(5));
    let mut found: HashMap<String, DevicePresence> = HashMap::new();
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match receiver.recv_timeout(remaining.min(Duration::from_millis(150))) {
            Ok(ServiceEvent::ServiceResolved(info)) => {
                let device_id = info
                    .get_property_val_str("device_id")
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                if device_id.is_empty() || device_id == self_device_id {
                    continue;
                }
                let lan_address = info
                    .get_addresses()
                    .iter()
                    .find(|ip| ip.is_ipv4())
                    .or_else(|| info.get_addresses().iter().next())
                    .map(|ip| ip.to_string())
                    .unwrap_or_default();
                if lan_address.is_empty() {
                    continue;
                }
                let control_port = info
                    .get_property_val_str("control_port")
                    .and_then(|v| v.parse::<u32>().ok())
                    .unwrap_or(info.get_port() as u32);
                let platform = match info.get_property_val_str("platform").unwrap_or_default() {
                    "windows" => PlatformKind::Windows as i32,
                    "android" => PlatformKind::Android as i32,
                    "linux" => PlatformKind::Linux as i32,
                    "macos" => PlatformKind::Macos as i32,
                    _ => PlatformKind::Unspecified as i32,
                };
                let presence = DevicePresence {
                    identity: Some(DeviceIdentity {
                        device_id: device_id.clone(),
                        display_name: info
                            .get_property_val_str("display_name")
                            .unwrap_or(&device_id)
                            .to_string(),
                        platform,
                        hostname: info
                            .get_property_val_str("hostname")
                            .unwrap_or_default()
                            .to_string(),
                        app_version: info
                            .get_property_val_str("app_version")
                            .unwrap_or_default()
                            .to_string(),
                    }),
                    lan_address,
                    control_port,
                    paired: info
                        .get_property_val_str("paired")
                        .is_some_and(|v| v == "true"),
                    reachable: true,
                    last_seen_ms: crate::pairing::now_ms(),
                };
                found.insert(device_id, presence);
            }
            Ok(_) => {}
            Err(err) if err.to_string().contains("disconnected") => break,
            Err(_) => {}
        }
    }
    let _ = daemon.shutdown();
    let mut devices: Vec<DevicePresence> = found.into_values().collect();
    devices.sort_by(|a, b| {
        let an = a.identity.as_ref().map(|i| i.display_name.as_str()).unwrap_or("");
        let bn = b.identity.as_ref().map(|i| i.display_name.as_str()).unwrap_or("");
        an.cmp(bn)
    });
    Ok(devices)
}

pub fn publish_presence(presence: &DevicePresence) -> io::Result<ServiceDaemon> {
    let daemon = ServiceDaemon::new().map_err(to_io_error)?;
    let service_name = format!(
        "{}-{}",
        presence
            .identity
            .as_ref()
            .map(|it| it.display_name.clone())
            .unwrap_or_else(|| "AkaDesk".to_string()),
        presence
            .identity
            .as_ref()
            .map(|it| it.device_id.clone())
            .unwrap_or_else(|| "device".to_string())
    );
    let host_name = format!(
        "{}.local.",
        presence
            .identity
            .as_ref()
            .map(|it| it.hostname.clone())
            .unwrap_or_else(|| "akadesk-host".to_string())
    );
    let ip = detect_local_ip().unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let properties = HashMap::from([
        (
            "device_id".to_string(),
            presence
                .identity
                .as_ref()
                .map(|it| it.device_id.clone())
                .unwrap_or_default(),
        ),
        (
            "display_name".to_string(),
            presence
                .identity
                .as_ref()
                .map(|it| it.display_name.clone())
                .unwrap_or_default(),
        ),
        (
            "platform".to_string(),
            platform_label(
                presence
                    .identity
                    .as_ref()
                    .map(|it| it.platform)
                    .unwrap_or(PlatformKind::Unspecified as i32),
            ),
        ),
        (
            "hostname".to_string(),
            presence
                .identity
                .as_ref()
                .map(|it| it.hostname.clone())
                .unwrap_or_default(),
        ),
        (
            "app_version".to_string(),
            presence
                .identity
                .as_ref()
                .map(|it| it.app_version.clone())
                .unwrap_or_default(),
        ),
        (
            "control_port".to_string(),
            presence.control_port.to_string(),
        ),
        ("paired".to_string(), presence.paired.to_string()),
        ("reachable".to_string(), presence.reachable.to_string()),
        (
            "last_seen_ms".to_string(),
            presence.last_seen_ms.to_string(),
        ),
    ]);
    let service = ServiceInfo::new(
        AKADESK_SERVICE_TYPE,
        &service_name,
        &host_name,
        ip,
        presence.control_port as u16,
        properties,
    )
    .map_err(to_io_error)?;
    daemon.register(service).map_err(to_io_error)?;
    Ok(daemon)
}

fn detect_local_ip() -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    Some(socket.local_addr().ok()?.ip())
}

fn platform_label(platform: i32) -> String {
    if platform == PlatformKind::Windows as i32 {
        "windows".to_string()
    } else if platform == PlatformKind::Android as i32 {
        "android".to_string()
    } else if platform == PlatformKind::Linux as i32 {
        "linux".to_string()
    } else {
        "unknown".to_string()
    }
}

fn to_io_error(err: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::Other, err.to_string())
}
