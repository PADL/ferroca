//! What a device lets each controller do.

use ferroca::classes::{Block, Gain};
use ferroca::net::tokio::{serve_tcp, serve_udp};
use ferroca::types::*;
use ferroca::wire::{Command, Parameters, encode_keep_alive};
use ferroca::{Access, Device, Request, Status};
use std::cell::{Cell, RefCell};
use std::net::SocketAddr;
use std::rc::Rc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};

mod common;
use common::{Controller, message, run};

const CHANNEL: ONo = 4999;
const GAIN: ONo = 5000;
const SECRET: ONo = 5001;
const DENIED: Status = Status::PermissionDenied;

#[derive(Debug, Clone, Copy, PartialEq)]
enum User {
    Engineer,
    Guest,
}

fn device() -> (Device, Rc<Gain>) {
    let device = Device::new();
    let root = device.root();
    let channel = device
        .add_numbered(&root, CHANNEL, Block::new("Channel"))
        .unwrap();
    let gain = Gain::new("Gain");
    gain.gain.set_range(-80.0, 10.0);
    let gain = device.add_numbered(&channel, GAIN, gain).unwrap();
    device
        .add_numbered(&channel, SECRET, Gain::new("Secret"))
        .unwrap();
    (device, gain)
}

fn connect(device: &Device, user: User) -> Controller {
    Controller::identified(device, 1 << 16, user)
}

/// Guests may only look, and not at everything.
fn restrict(device: &Device) {
    device.on_access(|request| {
        let is_guest = request.controller::<User>() != Some(&User::Engineer);
        let is_secret = request.object.root().ono() == SECRET;
        match request.access {
            Access::Write if is_guest => Err(DENIED),
            Access::Read if is_guest && is_secret => Err(DENIED),
            _ => Ok(()),
        }
    });
}

async fn subscribe(controller: &mut Controller, emitter_ono: ONo) -> Result<(), Status> {
    let event_id = EventID::new(1, 1);
    let event = Event {
        emitter_ono,
        event_id,
    };
    let parameters = (event, NotificationDeliveryMode::Normal, Vec::<u8>::new());
    controller.call(4, (3, 8), 3, parameters).await
}

#[test]
fn some_may_change_what_others_may_only_see() {
    run(async {
        let (device, gain) = device();
        restrict(&device);
        let mut engineer = connect(&device, User::Engineer);
        let mut guest = connect(&device, User::Guest);
        // one that the device knows nothing of
        let mut stranger = Controller::connect(&device);

        assert_eq!(engineer.call(GAIN, (4, 2), 1, -6f32).await, Ok(()));
        for other in [&mut guest, &mut stranger] {
            let set: Result<(), _> = other.call(GAIN, (4, 2), 1, 0f32).await;
            assert_eq!(set, Err(DENIED));
            let seen: (f32, f32, f32) = other.call(GAIN, (4, 1), 0, ()).await.unwrap();
            assert_eq!(seen.0, -6.0);
            // a lock would keep out those who may change it
            for lock in [3, 4, 6] {
                let locked: Result<(), _> = other.call(GAIN, (1, lock), 0, ()).await;
                assert_eq!(locked, Err(DENIED));
            }
            // nor may they stop everybody's notifications
            assert_eq!(other.call::<()>(4, (3, 3), 0, ()).await, Err(DENIED));
        }
        assert_eq!(gain.gain.get(), -6.0);
        assert_eq!(engineer.call(GAIN, (1, 3), 0, ()).await, Ok(()));
        assert_eq!(engineer.call(GAIN, (1, 4), 0, ()).await, Ok(()));
    });
}

#[test]
fn what_may_not_be_seen_cannot_be_subscribed_to() {
    run(async {
        let (device, gain) = device();
        restrict(&device);
        let mut guest = connect(&device, User::Guest);
        let read: Result<String, _> = guest.call(SECRET, (1, 5), 0, ()).await;
        assert_eq!(read, Err(DENIED));
        assert_eq!(subscribe(&mut guest, SECRET).await, Err(DENIED));
        let one = (
            SECRET,
            PropertyID::new(4, 1),
            NotificationDeliveryMode::Normal,
            Vec::<u8>::new(),
        );
        let one: Result<(), _> = guest.call(4, (3, 10), 4, one).await;
        assert_eq!(one, Err(DENIED));
        // though what may is, and that changes nothing of the subscription manager's
        assert_eq!(subscribe(&mut guest, GAIN).await, Ok(()));
        gain.gain.set(3.0);
        let (kind, pdu) = guest.receive().await;
        assert_eq!((kind, message(&pdu)[8]), (5, 0));
        assert_eq!(subscribe(&mut guest, 9999).await, Err(Status::BadONo));
    });
}

#[test]
fn only_some_may_delete_members() {
    run(async {
        let (device, _) = device();
        let channel = device.object(CHANNEL).unwrap();
        let channel = channel.cast::<Block>().unwrap();
        let this = device.clone();
        channel.delete_member.on_call(move |member| {
            let is_removed = this.remove(member);
            async move { is_removed.then_some(()).ok_or(Status::BadONo) }
        });
        device.on_access(|request| {
            let is_block = request.object.cast::<Block>().is_some();
            let is_deletion = is_block && request.method == Some(MethodID::new(3, 4));
            let is_engineer = request.controller() == Some(&User::Engineer);
            (!is_deletion || is_engineer).then_some(()).ok_or(DENIED)
        });
        let mut guest = connect(&device, User::Guest);
        let deleted: Result<(), _> = guest.call(CHANNEL, (3, 4), 1, GAIN).await;
        assert_eq!(deleted, Err(DENIED));
        assert!(device.object(GAIN).is_some());
        // it may do anything else
        assert_eq!(guest.call(GAIN, (4, 2), 1, 0f32).await, Ok(()));
        let mut engineer = connect(&device, User::Engineer);
        assert_eq!(engineer.call(CHANNEL, (3, 4), 1, GAIN).await, Ok(()));
        assert!(device.object(GAIN).is_none());
    });
}

#[test]
fn each_command_is_asked_about_once() {
    run(async {
        let (device, _) = device();
        let asked = Rc::new(RefCell::new(Vec::new()));
        let (noted, is_open) = (asked.clone(), Rc::new(Cell::new(false)));
        let open = is_open.clone();
        device.on_access(move |request| {
            let method = request.method.map(|m| (m.def_level, m.method_index));
            noted
                .borrow_mut()
                .push((request.object.root().ono(), method, request.access));
            open.get().then_some(()).ok_or(DENIED)
        });
        let mut controller = Controller::connect(&device);
        let gain: Result<(f32, f32, f32), _> = controller.call(GAIN, (4, 1), 0, ()).await;
        assert_eq!(gain, Err(DENIED));
        // it may change its mind
        is_open.set(true);
        assert_eq!(controller.call(GAIN, (4, 2), 1, 0f32).await, Ok(()));
        assert_eq!(subscribe(&mut controller, GAIN).await, Ok(()));
        let expected = [
            (GAIN, Some((4, 1)), Access::Read),
            (GAIN, Some((4, 2)), Access::Write),
            (GAIN, None, Access::Read),
        ];
        assert_eq!(*asked.borrow(), expected);
    });
}

/// A command that has an answer.
fn get_gain() -> Vec<u8> {
    let command = Command {
        handle: 1,
        target: GAIN,
        method: MethodID::new(4, 1),
        parameters: Parameters::default(),
    };
    command.to_pdu(true).unwrap()
}

/// Notes who asks for anything, as `find` tells it.
fn note_controllers<T: 'static>(
    device: &Device,
    find: impl Fn(&Request<'_>) -> Option<T> + 'static,
) -> Rc<RefCell<Vec<Option<T>>>> {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let noted = seen.clone();
    device.on_access(move |request| {
        noted.borrow_mut().push(find(request));
        Ok(())
    });
    seen
}

#[test]
fn a_controller_on_the_network_is_its_address() {
    run(async {
        let (device, _) = device();
        let seen = note_controllers(&device, |request| {
            request.controller::<SocketAddr>().copied()
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut reply = [0; 512];
        let controllers = async {
            let mut tcp = TcpStream::connect(listener.local_addr().unwrap())
                .await
                .unwrap();
            tcp.write_all(&get_gain()).await.unwrap();
            assert!(tcp.read(&mut reply).await.unwrap() > 0);
            let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            udp.connect(socket.local_addr().unwrap()).await.unwrap();
            let keep_alive = encode_keep_alive(Duration::from_secs(1)).unwrap();
            udp.send(&keep_alive).await.unwrap();
            udp.send(&get_gain()).await.unwrap();
            while seen.borrow().len() < 2 {
                udp.recv(&mut reply).await.unwrap();
            }
            [tcp.local_addr().unwrap(), udp.local_addr().unwrap()].map(Some)
        };
        tokio::select! {
            _ = serve_tcp(&device, &listener) => unreachable!(),
            _ = serve_udp(&device, &socket) => unreachable!(),
            addresses = controllers => assert_eq!(*seen.borrow(), addresses),
        }
    });
}

#[cfg(target_os = "linux")]
#[test]
fn a_controller_on_a_unix_socket_is_its_user() {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net as unix;
    use tokio::net::{UnixListener, UnixStream, unix::UCred};
    run(async {
        let (device, _) = device();
        let seen = note_controllers(&device, |request| request.controller::<UCred>()?.pid());
        // one with no file
        let name = format!("ferroca-access-{}", std::process::id());
        let address = unix::SocketAddr::from_abstract_name(name).unwrap();
        let listener = unix::UnixListener::bind_addr(&address).unwrap();
        listener.set_nonblocking(true).unwrap();
        let listener = UnixListener::from_std(listener).unwrap();
        let controller = async {
            let stream = unix::UnixStream::connect_addr(&address).unwrap();
            stream.set_nonblocking(true).unwrap();
            let mut stream = UnixStream::from_std(stream).unwrap();
            stream.write_all(&get_gain()).await.unwrap();
            assert!(stream.read(&mut [0; 512]).await.unwrap() > 0);
        };
        tokio::select! {
            _ = ferroca::net::tokio::serve_unix(&device, &listener) => unreachable!(),
            () = controller => assert_eq!(*seen.borrow(), [Some(std::process::id() as i32)]),
        }
    });
}
