//! Whether a device is found by mDNS, on this machine alone.

use ferroca::Device;
use ferroca::net::mdns::Advertisement;
use ferroca::types::ModelGUID;
use mdns_sd::{IfKind, Receiver, ServiceDaemon, ServiceEvent};
use std::net::{Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

const ADDRESS: SocketAddr = SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::LOCALHOST), 65_123);

/// What `pick` makes of the first event that it wants. Others' devices may be there too.
fn wait<T>(events: &Receiver<ServiceEvent>, mut pick: impl FnMut(ServiceEvent) -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let event = events.recv_deadline(deadline).expect("it is told of");
        if let Some(picked) = pick(event) {
            return picked;
        }
    }
}

fn found(name: &str) -> impl Fn(ServiceEvent) -> Option<Box<mdns_sd::ResolvedService>> {
    let name = format!("{name}._oca._tcp.local.");
    move |event| match event {
        ServiceEvent::ServiceResolved(service) if service.fullname == name => Some(service),
        _ => None,
    }
}

fn gone(name: &str) -> impl Fn(ServiceEvent) -> Option<()> {
    let name = format!("{name}._oca._tcp.local.");
    move |event| match event {
        ServiceEvent::ServiceRemoved(_, removed) => (removed == name).then_some(()),
        _ => None,
    }
}

#[test]
fn a_device_is_found_renamed_and_gone() {
    let device = Device::new();
    let manager = device.device_manager();
    let first = format!("Desk {}", std::process::id());
    manager.device_name.set(first.clone());
    manager.serial_number.set("7".into());
    manager.model_guid.set(ModelGUID {
        reserved: [0],
        mfr_code: [0x0a, 0xe9, 0x1b],
        model_code: [1, 1, 2, 0],
    });

    let browser = ServiceDaemon::new().unwrap();
    browser.disable_interface(IfKind::All).unwrap();
    browser.enable_interface(IfKind::LoopbackV4).unwrap();
    let events = browser.browse("_oca._tcp.local.").unwrap();

    let mut advertisement = Advertisement::new(&device, ADDRESS, None).unwrap();
    let service = wait(&events, found(&first));
    assert_eq!(service.port, 65_123);
    let addresses: Vec<_> = service.addresses.iter().map(|ip| ip.to_ip_addr()).collect();
    assert_eq!(addresses, [ADDRESS.ip()]);
    let records: Vec<_> = service.txt_properties.iter().collect();
    let records: Vec<_> = records.iter().map(|r| (r.key(), r.val_str())).collect();
    let expected = [
        ("txtvers", "1"),
        ("protovers", "4"),
        ("modelGUID", "0AE91B01010200"),
        ("serialNumber", "7"),
    ];
    assert_eq!(records, expected);

    let second = format!("Stage {}", std::process::id());
    manager.device_name.set(second.clone());
    advertisement.refresh(&device).unwrap();
    // in either order
    let (mut is_gone, mut is_found) = (false, false);
    wait(&events, |event| {
        is_gone |= gone(&first)(event.clone()).is_some();
        is_found |= found(&second)(event).is_some();
        (is_gone && is_found).then_some(())
    });

    drop(advertisement);
    wait(&events, gone(&second));
    let _ = browser.shutdown();
}
