//! NMOS clients and a registry, for a device whose streams only say what they were asked.

mod common;

use common::{Controller, run};
use embedded_io_adapters::tokio_1::FromTokio;
use ferroca::aes67::*;
use ferroca::net::tokio::TokioClock;
use ferroca::nmos::{Config, Connect, Node, Registries, Registry, Timestamp};
use ferroca::types::*;
use ferroca::{Device, Status};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::rc::Rc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};
use tokio::task::spawn_local;
use tokio::time::{Instant, sleep};

const APPLICATION: ONo = 4097;
const NODE: &str = "/x-nmos/node/v1.3";
const SINGLE: &str = "/x-nmos/connection/v1.1/single";
/// What the device's clock says when a test starts.
const START: u64 = 1000;
const SDP: &str = "v=0\r\no=- 1 1 IN IP4 192.0.2.9\r\ns=Desk\r\nt=0 0\r\n\
    m=audio 5006 RTP/AVP 96\r\nc=IN IP4 239.1.2.3/32\r\na=rtpmap:96 L24/48000/2\r\n\
    a=source-filter: incl IN IP4 239.1.2.3 192.0.2.9\r\n";
/// What the output says it sends, once it is connected.
const OURS: &str = "v=0\r\ns=Ours\r\nm=audio 5004 RTP/AVP 96\r\n";

#[derive(Default)]
struct Asked {
    calls: RefCell<Vec<String>>,
    sdp: RefCell<String>,
    /// The first word of the method that is to fail, once.
    failing: Cell<Option<&'static str>>,
    /// How long everything takes.
    delay: Cell<Duration>,
}

struct Fake(Rc<Asked>);

impl Fake {
    async fn ask(&self, call: String) -> Result<(), Status> {
        sleep(self.0.delay.get()).await;
        let failing = self.0.failing.get();
        let is_failing = failing.is_some_and(|method| call.starts_with(method));
        if is_failing {
            self.0.failing.set(None);
        }
        self.0.calls.borrow_mut().push(call);
        match is_failing {
            true => Err(Status::DeviceError),
            false => Ok(()),
        }
    }
}

impl Streams for Fake {
    async fn configure(&self, endpoint: Endpoint, sdp: &str) -> Result<Flow, Status> {
        *self.0.sdp.borrow_mut() = sdp.into();
        self.ask(format!("configure {endpoint:?}")).await?;
        Ok(flow([239, 1, 2, 3]))
    }

    async fn clear(&self, endpoint: Endpoint) -> Result<(), Status> {
        self.ask(format!("clear {endpoint:?}")).await
    }

    async fn connect(&self, endpoint: Endpoint) -> Result<Option<String>, Status> {
        self.ask(format!("connect {endpoint:?}")).await?;
        Ok(matches!(endpoint, Endpoint::Output(_)).then(|| OURS.into()))
    }

    async fn set_started(&self, endpoint: Endpoint, started: bool) -> Result<(), Status> {
        self.ask(format!("set_started {endpoint:?} {started}"))
            .await
    }

    async fn disconnect(&self, endpoint: Endpoint) -> Result<(), Status> {
        self.ask(format!("disconnect {endpoint:?}")).await
    }
}

fn flow(destination: [u8; 4]) -> Flow {
    Flow {
        mode: l24(48000.0, 2, 1e-3),
        source: Ipv4Addr::new(192, 0, 2, 1),
        source_port: 5004,
        destination: destination.into(),
        destination_port: 5004,
        time_to_live: 32,
        payload_type: 96,
        timestamp_offset: 0,
    }
}

/// A device with an NMOS node, which has a receiver and a sender.
struct Unit {
    device: Device,
    endpoints: Endpoints,
    node: Node,
    asked: Rc<Asked>,
}

impl Unit {
    fn new() -> Self {
        let device = Device::new();
        device.device_manager().device_name.set("Box".into());
        let stream = |name: &str| Stream {
            name: name.into(),
            mode: l24(48000.0, 2, 1e-3),
        };
        let description = Description {
            name: "Streams".into(),
            interface: "eth0".into(),
            inputs: vec![stream("In")],
            outputs: vec![stream("Out")],
            ..Default::default()
        };
        let endpoints = Endpoints::add(&device, &device.root(), 4096, description).unwrap();
        let asked = Rc::new(Asked::default());
        endpoints.control(Fake(asked.clone()));
        endpoints.set_flow(Endpoint::Output(0), Some(flow([239, 69, 0, 1])));
        let start = Instant::now();
        let config = Config {
            seed: "box".into(),
            address: "192.0.2.1:8080".parse().unwrap(),
            hostname: None,
            mac_address: [0, 1, 2, 3, 4, 0xab],
        };
        let now = move || Timestamp(Duration::from_secs(START) + start.elapsed());
        let node = Node::new(&device, &endpoints, config, now);
        let running = node.clone();
        spawn_local(async move { running.run(&TokioClock::default()).await });
        Self {
            device,
            endpoints,
            node,
            asked,
        }
    }

    fn client(&self) -> Http {
        self.connect("192.0.2.7:1234")
    }

    /// A client that is at another address.
    fn connect(&self, address: &str) -> Http {
        let address: SocketAddr = address.parse().unwrap();
        let (stream, theirs) = duplex(1 << 16);
        let node = self.node.clone();
        spawn_local(async move {
            node.serve(FromTokio::new(theirs), address, &TokioClock::default())
                .await;
        });
        Http { stream }
    }

    fn take_calls(&self) -> Vec<String> {
        self.asked.calls.take()
    }
}

struct Http {
    stream: DuplexStream,
}

/// Reads up to the end of some headers, then a body as long as they say.
async fn read_message(stream: &mut DuplexStream) -> Option<(String, String)> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(stream.read_u8().await.ok()?);
    }
    let head = String::from_utf8(head).unwrap();
    let len = head.lines().find_map(|line| {
        let (name, value) = line.split_once(": ")?;
        name.eq_ignore_ascii_case("content-length")
            .then(|| value.parse().unwrap())
    });
    let mut body = vec![0; len.unwrap_or(0)];
    stream.read_exact(&mut body).await.unwrap();
    Some((head, String::from_utf8(body).unwrap()))
}

impl Http {
    /// The response's status, headers and body.
    async fn raw(&mut self, method: &str, path: &str, body: &str) -> (u16, String, String) {
        let len = body.len();
        let request =
            format!("{method} {path} HTTP/1.1\r\nHost: x\r\nContent-Length: {len}\r\n\r\n{body}");
        self.stream.write_all(request.as_bytes()).await.unwrap();
        if method == "HEAD" {
            return (0, String::new(), String::new());
        }
        let (head, body) = read_message(&mut self.stream).await.unwrap();
        (head[9..12].parse().unwrap(), head, body)
    }

    async fn call(&mut self, method: &str, path: &str, body: &str) -> (u16, Value) {
        let (code, _, body) = self.raw(method, path, body).await;
        (code, serde_json::from_str(&body).unwrap())
    }

    async fn get(&mut self, path: &str) -> Value {
        let (code, body) = self.call("GET", path, "").await;
        assert_eq!(code, 200, "{path}: {body}");
        body
    }

    /// The only one of the senders or receivers, as IS-04 has it.
    async fn only(&mut self, kind: &str) -> Value {
        let all = self.get(&format!("{NODE}/{kind}")).await;
        assert_eq!(all.as_array().unwrap().len(), 1);
        all[0].clone()
    }

    async fn path(&mut self, kind: &str) -> String {
        let id = self.only(kind).await["id"].as_str().unwrap().to_string();
        format!("{SINGLE}/{kind}/{id}")
    }

    async fn stage(&mut self, path: &str, body: Value) -> (u16, Value) {
        let path = format!("{path}/staged");
        self.call("PATCH", &path, &body.to_string()).await
    }
}

fn now(is_enabled: bool) -> Value {
    json!({ "master_enable": is_enabled, "activation": { "mode": "activate_immediate" } })
}

fn with_sdp(sdp: &str) -> Value {
    let mut request = now(true);
    request["transport_file"] = json!({ "data": sdp, "type": "application/sdp" });
    request
}

#[test]
fn the_resources_refer_to_each_other() {
    run(async {
        let unit = Unit::new();
        let mut client = unit.client();
        let node = client.get(&format!("{NODE}/self")).await;
        assert_eq!(node["id"], unit.node.id());
        assert_eq!(node["label"], "Box");
        assert_eq!(node["interfaces"][0]["port_id"], "00-01-02-03-04-ab");
        let device = client.only("devices").await;
        assert_eq!(device["node_id"], node["id"]);
        assert_eq!(
            device["senders"],
            json!([client.only("senders").await["id"]])
        );
        let control = &device["controls"][1];
        assert_eq!(control["type"], "urn:x-nmos:control:sr-ctrl/v1.1");
        let href = "http://192.0.2.1:8080/x-nmos/connection/v1.1/";
        assert_eq!(control["href"], href);
        let source = client.only("sources").await;
        assert_eq!(source["device_id"], device["id"]);
        assert_eq!(source["channels"].as_array().unwrap().len(), 2);
        let flow = client.only("flows").await;
        assert_eq!(flow["source_id"], source["id"]);
        assert_eq!(flow["media_type"], "audio/L24");
        assert_eq!(flow["bit_depth"], 24);
        assert_eq!(flow["sample_rate"]["numerator"], 48000);
        let sender = client.only("senders").await;
        assert_eq!(sender["flow_id"], flow["id"]);
        assert_eq!(sender["label"], "Out");
        assert_eq!(sender["transport"], "urn:x-nmos:transport:rtp.mcast");
        let receiver = client.only("receivers").await;
        assert_eq!(receiver["caps"]["media_types"], json!(["audio/L24"]));
        let idle = json!({ "sender_id": null, "active": false });
        assert_eq!(receiver["subscription"], idle);
        assert_eq!(receiver["interface_bindings"], json!(["eth0"]));
    });
}

#[test]
fn a_path_may_end_with_a_slash() {
    run(async {
        let unit = Unit::new();
        let mut client = unit.client();
        assert_eq!(client.get("/").await, json!(["x-nmos/"]));
        for path in ["/x-nmos", "/x-nmos/"] {
            assert_eq!(client.get(path).await, json!(["connection/", "node/"]));
        }
        let versions = client.get("/x-nmos/connection/").await;
        assert_eq!(versions, json!(["v1.1/", "v1.2/"]));
        let receiver = client.path("receivers").await;
        let parts = client.get(&format!("{receiver}/")).await;
        let expected = json!(["constraints/", "staged/", "active/", "transporttype/"]);
        assert_eq!(parts, expected);
        for path in ["/x-nmos//node", "/x-nmos/node/v1.3/nodes", "/other"] {
            let (code, error) = client.call("GET", path, "").await;
            assert_eq!((code, &error["code"]), (404, &json!(404)), "{path}");
        }
        let (code, head, _) = client.raw("PATCH", "/x-nmos", "{}").await;
        assert!(code == 405 && head.contains("Allow: GET, HEAD, OPTIONS\r\n"));
        let path = format!("{receiver}/staged");
        let (code, head, _) = client.raw("OPTIONS", &path, "").await;
        assert!(
            code == 200
                && head.contains("Access-Control-Allow-Methods: GET, HEAD, OPTIONS, PATCH\r\n")
        );
        assert!(head.contains("Access-Control-Allow-Origin: *\r\n"));
    });
}

#[test]
fn a_client_that_is_not_understood_is_let_go() {
    run(async {
        let unit = Unit::new();
        let mut client = unit.client();
        client.stream.write_all(b"What?\r\n\r\n").await.unwrap();
        let (head, _) = read_message(&mut client.stream).await.unwrap();
        assert!(head.starts_with("HTTP/1.1 400 "));
        assert!(client.stream.read_u8().await.is_err());

        let mut client = unit.client();
        let (code, _) = client.call("PATCH", "/x-nmos", &"x".repeat(300_000)).await;
        assert_eq!(code, 413);
        // nothing of that is left to be taken for another request
        assert_eq!(client.get("/").await, json!(["x-nmos/"]));

        // or one that says nothing
        let mut client = unit.client();
        let start = Instant::now();
        assert!(client.stream.read_u8().await.is_err());
        assert_eq!(start.elapsed().as_secs(), 15);
    });
}

#[test]
fn a_head_request_is_answered_without_a_body() {
    run(async {
        let unit = Unit::new();
        let mut client = unit.client();
        client.raw("HEAD", "/x-nmos", "").await;
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(client.stream.read_u8().await.unwrap());
        }
        // which would otherwise be taken for the start of this
        assert_eq!(client.get("/").await, json!(["x-nmos/"]));
    });
}

#[test]
fn a_receiver_is_connected_and_disconnected() {
    run(async {
        let unit = Unit::new();
        let mut client = unit.client();
        let path = client.path("receivers").await;
        let before = client.only("receivers").await["version"].clone();
        let sender = "2ed6657d-e927-568b-95e1-2665a8aea6a2";
        let mut request = with_sdp(SDP);
        request["sender_id"] = sender.into();
        let (code, staged) = client.stage(&path, request).await;
        assert_eq!(code, 200, "{staged}");
        assert_eq!(staged["activation"]["activation_time"], "1000:0");
        let calls = [
            "configure Input(0)",
            "connect Input(0)",
            "set_started Input(0) true",
        ];
        assert_eq!(unit.take_calls(), calls);
        assert_eq!(*unit.asked.sdp.borrow(), SDP);

        let active = client.get(&format!("{path}/active")).await;
        assert_eq!(active["master_enable"], true);
        assert_eq!(active["sender_id"], sender);
        assert_eq!(active["transport_file"]["data"], SDP);
        assert_eq!(active["activation"]["mode"], "activate_immediate");
        let expected = json!([{
            "source_ip": "192.0.2.9", "multicast_ip": "239.1.2.3", "interface_ip": "192.0.2.1",
            "destination_port": 5006, "rtp_enabled": true,
        }]);
        assert_eq!(active["transport_params"], expected);
        let staged = client.get(&format!("{path}/staged")).await;
        assert_eq!(staged["activation"]["mode"], Value::Null);
        let receiver = client.only("receivers").await;
        let subscription = json!({ "sender_id": sender, "active": true });
        assert_eq!(receiver["subscription"], subscription);
        assert_ne!(receiver["version"], before);

        assert_eq!(client.stage(&path, now(false)).await.0, 200);
        assert_eq!(unit.take_calls()[0], "disconnect Input(0)");
        let receiver = client.only("receivers").await;
        let idle = json!({ "sender_id": null, "active": false });
        assert_eq!(receiver["subscription"], idle);
    });
}

#[test]
fn parameters_win_over_a_transport_file() {
    run(async {
        let unit = Unit::new();
        let mut client = unit.client();
        let path = client.path("receivers").await;
        let mut request = with_sdp(SDP);
        request["transport_params"] = json!([{ "multicast_ip": "239.9.9.9", "source_ip": null }]);
        assert_eq!(client.stage(&path, request).await.0, 200);
        let sdp = unit.asked.sdp.borrow().clone();
        assert!(sdp.contains("m=audio 5006 ") && sdp.contains("c=IN IP4 239.9.9.9/32\r\n"));
        assert!(!sdp.contains("source-filter"));

        // the rest is as it was when only an address is given
        let request = json!({
            "transport_params": [{ "destination_port": 5010 }],
            "activation": { "mode": "activate_immediate" },
        });
        assert_eq!(client.stage(&path, request).await.0, 200);
        let sdp = unit.asked.sdp.borrow().clone();
        assert!(sdp.contains("m=audio 5010 ") && sdp.contains("239.9.9.9/32"));
        let active = client.get(&format!("{path}/active")).await;
        assert_eq!(active["transport_params"][0]["destination_port"], 5010);
    });
}

#[test]
fn a_sender_is_connected_and_disconnected() {
    run(async {
        let unit = Unit::new();
        let mut client = unit.client();
        let path = client.path("senders").await;
        let file = format!("{path}/transportfile");
        assert_eq!(client.call("GET", &file, "").await.0, 404);
        assert_eq!(client.stage(&path, now(true)).await.0, 200);
        let calls = ["connect Output(0)", "set_started Output(0) true"];
        assert_eq!(unit.take_calls(), calls);
        let (code, head, sdp) = client.raw("GET", &file, "").await;
        assert_eq!((code, &sdp[..]), (200, OURS));
        assert!(head.contains("Content-Type: application/sdp\r\n"));
        // there is nothing more to do
        assert_eq!(client.stage(&path, now(true)).await.0, 200);
        assert!(unit.take_calls().is_empty());

        // it sends to where the device has it send, and nowhere else
        let constraints = client.get(&format!("{path}/constraints")).await;
        assert_eq!(
            constraints[0]["destination_ip"],
            json!({ "enum": ["239.69.0.1"] })
        );
        let elsewhere = json!({ "transport_params": [{ "destination_ip": "239.9.9.9" }] });
        assert_eq!(client.stage(&path, elsewhere).await.0, 400);
        let same = json!({ "transport_params": [{ "destination_ip": "239.69.0.1", "source_port": "auto" }] });
        assert_eq!(client.stage(&path, same).await.0, 200);

        assert_eq!(client.stage(&path, now(false)).await.0, 200);
        assert_eq!(unit.take_calls(), ["disconnect Output(0)"]);
        assert_eq!(client.call("GET", &file, "").await.0, 404);
    });
}

#[test]
fn what_cannot_be_staged_is_refused() {
    run(async {
        let unit = Unit::new();
        let mut client = unit.client();
        let path = client.path("receivers").await;
        let staged = format!("{path}/staged");
        let before = client.get(&staged).await;
        for bad in [
            json!([]),
            json!({ "bad": 1 }),
            json!({ "receiver_id": null }),
            json!({ "master_enable": null }),
            json!({ "sender_id": "x" }),
            json!({ "transport_params": {} }),
            json!({ "transport_params": [] }),
            json!({ "transport_params": [{}, {}] }),
            json!({ "transport_params": [{ "bad": 1 }] }),
            json!({ "transport_params": [{ "destination_port": 0 }] }),
            json!({ "transport_params": [{ "destination_port": "5004" }] }),
            json!({ "transport_params": [{ "multicast_ip": "auto" }] }),
            json!({ "transport_params": [{ "multicast_ip": "ff02::1" }] }),
            json!({ "transport_params": [{ "interface_ip": "192.0.2.77" }] }),
            json!({ "transport_file": { "data": SDP } }),
            json!({ "transport_file": { "data": "v=0", "type": "application/sdp" } }),
            json!({ "transport_file": { "data": SDP, "type": "text/plain" } }),
            json!({ "activation": {} }),
            json!({ "activation": { "mode": "activate" } }),
            json!({ "activation": { "mode": "activate_scheduled_relative" } }),
            json!({ "activation": { "mode": "activate_scheduled_relative", "requested_time": "5" } }),
            json!({ "activation": { "mode": "activate_scheduled_relative", "requested_time": "90000:0" } }),
            json!({ "master_enable": true, "activation": { "mode": "activate_scheduled_absolute", "requested_time": "99999999999999999999:0" } }),
        ] {
            let (code, error) = client.stage(&path, bad.clone()).await;
            assert_eq!((code, &error["code"]), (400, &json!(400)), "{bad}");
            assert_eq!(client.get(&staged).await, before, "{bad}");
        }
        assert_eq!(client.call("PATCH", &staged, "{").await.0, 400);
        assert!(unit.take_calls().is_empty());
    });
}

#[test]
fn an_activation_is_scheduled() {
    run(async {
        let unit = Unit::new();
        let mut client = unit.client();
        let path = client.path("receivers").await;
        let later = |mode: &str, time: &str| {
            let mut request = with_sdp(SDP);
            request["activation"] = json!({ "mode": mode, "requested_time": time });
            request
        };
        let request = later("activate_scheduled_relative", "10:500000000");
        let (code, staged) = client.stage(&path, request).await;
        assert_eq!(code, 202);
        assert_eq!(staged["activation"]["activation_time"], "1010:500000000");
        sleep(Duration::from_secs(10)).await;
        assert!(unit.take_calls().is_empty());
        // until it happens, only to cancel it is allowed
        assert_eq!(client.stage(&path, now(false)).await.0, 423);
        assert_eq!(client.stage(&path, json!({})).await.0, 423);
        sleep(Duration::from_millis(600)).await;
        assert_eq!(unit.take_calls().len(), 3);
        let active = client.get(&format!("{path}/active")).await;
        assert_eq!(active["activation"]["mode"], "activate_scheduled_relative");
        assert_eq!(active["activation"]["requested_time"], "10:500000000");

        let mut request = later("activate_scheduled_absolute", "1020:0");
        request["master_enable"] = false.into();
        assert_eq!(client.stage(&path, request).await.0, 202);
        let cancel = json!({ "activation": { "mode": null } });
        let (code, staged) = client.stage(&path, cancel).await;
        assert_eq!((code, &staged["activation"]["mode"]), (200, &Value::Null));
        sleep(Duration::from_secs(30)).await;
        assert!(unit.take_calls().is_empty());
        // one that is past is not waited for
        let mut client = unit.client();
        let mut request = later("activate_scheduled_absolute", "5:0");
        request["master_enable"] = false.into();
        assert_eq!(client.stage(&path, request).await.0, 202);
        sleep(Duration::from_millis(1)).await;
        assert!(!unit.take_calls().is_empty());
    });
}

#[test]
fn several_are_staged_at_once() {
    run(async {
        let unit = Unit::new();
        let mut client = unit.client();
        let bulk = "/x-nmos/connection/v1.2/bulk/receivers";
        let id = client.only("receivers").await["id"].clone();
        let request = json!([
            { "id": "x", "params": {} },
            { "id": id, "params": { "bad": 1 } },
            { "id": id, "params": with_sdp(SDP) },
        ]);
        let (code, results) = client.call("POST", bulk, &request.to_string()).await;
        assert_eq!(code, 200);
        let codes = results.as_array().unwrap().iter();
        let codes = Vec::from_iter(codes.map(|result| result["code"].as_u64().unwrap()));
        assert_eq!(codes, [404, 400, 200]);
        assert_eq!(results[2]["id"], id);
        assert_eq!(client.call("GET", bulk, "").await.0, 405);
        assert_eq!(client.call("POST", bulk, "[{}]").await.0, 400);
    });
}

#[test]
fn a_receiver_that_cannot_be_changed_goes_on_as_it_was() {
    run(async {
        let unit = Unit::new();
        let mut client = unit.client();
        let path = client.path("receivers").await;
        assert_eq!(client.stage(&path, with_sdp(SDP)).await.0, 200);
        let active = client.get(&format!("{path}/active")).await;
        let staged = client.get(&format!("{path}/staged")).await;
        let other = with_sdp(&SDP.replace("239.1.2.3", "239.4.4.4"));
        let mut other_later = other.clone();
        other_later["master_enable"] = false.into();
        unit.take_calls();
        for (failing, request) in [
            ("configure", &other),
            ("configure", &other_later),
            ("connect", &other),
            ("set_started", &other),
            ("disconnect", &now(false)),
        ] {
            unit.asked.failing.set(Some(failing));
            let (code, error) = client.stage(&path, request.clone()).await;
            assert_eq!(code, 500, "{error}");
            assert_eq!(error["debug"], "DeviceError");
            assert_eq!(unit.asked.failing.get(), None);
            assert_eq!(client.get(&format!("{path}/active")).await, active);
            assert_eq!(client.get(&format!("{path}/staged")).await, staged);
            let calls = unit.take_calls();
            if ["configure", "disconnect"].contains(&failing) {
                assert_eq!(
                    calls,
                    [format!("{failing} Input(0)")],
                    "it is not interrupted"
                );
            }
        }
    });
}

#[test]
fn what_an_endpoint_does_already_is_not_disturbed() {
    run(async {
        let unit = Unit::new();
        let mut client = unit.client();
        let path = client.path("receivers").await;
        assert_eq!(client.stage(&path, with_sdp(SDP)).await.0, 200);
        assert_eq!(unit.take_calls().len(), 3);
        let version = client.only("receivers").await["version"].clone();
        let sender = "2ed6657d-e927-568b-95e1-2665a8aea6a2";
        let mut request = now(true);
        request["sender_id"] = sender.into();
        for request in [with_sdp(SDP), request] {
            assert_eq!(client.stage(&path, request).await.0, 200);
        }
        assert!(unit.take_calls().is_empty());
        let receiver = client.only("receivers").await;
        assert_eq!(receiver["subscription"]["sender_id"], sender);
        assert_ne!(receiver["version"], version);

        // it still has its stream when it is enabled again
        client.stage(&path, now(false)).await;
        client.stage(&path, now(true)).await;
        let calls = [
            "disconnect Input(0)",
            "connect Input(0)",
            "set_started Input(0) true",
        ];
        assert_eq!(unit.take_calls(), calls);
    });
}

#[test]
fn what_is_only_connected_can_be_started() {
    run(async {
        let unit = Unit::new();
        let mut client = unit.client();
        let mut controller = Controller::connect(&unit.device);
        let configure = (1u32, SDP, MediaIDType::None, "");
        let _: () = controller
            .call(APPLICATION, (4, 5), 4, configure)
            .await
            .unwrap();
        let both = [
            ("senders", Endpoint::Output(0)),
            ("receivers", Endpoint::Input(0)),
        ];
        for (kind, endpoint) in both {
            let connect = (endpoint.id(), MediaStreamEndpointCommand::Connect);
            let _: () = controller
                .call(APPLICATION, (3, 27), 2, connect)
                .await
                .unwrap();
            let path = client.path(kind).await;
            unit.take_calls();
            // it stays connected if it cannot be started
            unit.asked.failing.set(Some("set_started"));
            assert_eq!(client.stage(&path, now(true)).await.0, 500);
            assert_eq!(unit.take_calls().len(), 1);
            assert_eq!(client.stage(&path, now(true)).await.0, 200);
            assert_eq!(unit.take_calls().len(), 1, "{kind}");
            let status = unit.endpoints.status(endpoint).unwrap();
            assert_eq!(status.state, MediaStreamEndpointState::Running);
        }

        // or if it cannot have another stream
        let stop = (1u32, MediaStreamEndpointCommand::Stop);
        let _: () = controller
            .call(APPLICATION, (3, 27), 2, stop)
            .await
            .unwrap();
        let path = client.path("receivers").await;
        unit.asked.failing.set(Some("set_started"));
        let other = with_sdp(&SDP.replace("239.1.2.3", "239.4.4.4"));
        assert_eq!(client.stage(&path, other).await.0, 500);
        let status = unit.endpoints.status(Endpoint::Input(0)).unwrap();
        assert_eq!(status.state, MediaStreamEndpointState::Connected);
        assert_eq!(*unit.asked.sdp.borrow(), SDP);
    });
}

#[test]
fn what_another_controller_does_is_shown() {
    run(async {
        let unit = Unit::new();
        let mut client = unit.client();
        let mut controller = Controller::connect(&unit.device);
        // which is not to say that they are of no interest to anyone else
        let _: () = controller.call(4, (3, 3), 0, ()).await.unwrap();
        let configure = (1u32, SDP, MediaIDType::None, "");
        let _: () = controller
            .call(APPLICATION, (4, 5), 4, configure)
            .await
            .unwrap();
        let start = (1u32, MediaStreamEndpointCommand::ConnectAndStart);
        let _: () = controller
            .call(APPLICATION, (3, 27), 2, start)
            .await
            .unwrap();
        let receiver = client.only("receivers").await;
        assert_eq!(receiver["subscription"]["active"], true);
        let path = client.path("receivers").await;
        let active = client.get(&format!("{path}/active")).await;
        let parameters = &active["transport_params"][0];
        assert_eq!(parameters["multicast_ip"], "239.1.2.3");
        let staged = client.get(&format!("{path}/staged")).await;
        assert_eq!(staged["transport_params"][0], *parameters);

        let label = (1u32, "Other");
        let _: () = controller
            .call(APPLICATION, (3, 28), 2, label)
            .await
            .unwrap();
        assert_eq!(client.only("receivers").await["label"], "Other");
    });
}

#[test]
fn a_client_is_a_controller_like_any_other() {
    run(async {
        let unit = Unit::new();
        let mut client = unit.client();
        let path = client.path("receivers").await;
        // while another has the application locked
        let mut controller = Controller::connect(&unit.device);
        let _: () = controller.call(APPLICATION, (1, 6), 0, ()).await.unwrap();
        let (code, _) = client.stage(&path, with_sdp(SDP)).await;
        assert_eq!(code, 423);
        assert!(unit.take_calls().is_empty());
        drop(controller);
        sleep(Duration::from_millis(1)).await;

        unit.device.on_access(move |request| {
            let address = request.controller::<SocketAddr>();
            match address.is_some_and(|address| address.ip() == Ipv4Addr::new(192, 0, 2, 7)) {
                true => Ok(()),
                false => Err(Status::PermissionDenied),
            }
        });
        let mut later = with_sdp(SDP);
        later["activation"] =
            json!({ "mode": "activate_scheduled_relative", "requested_time": "9:0" });
        assert_eq!(client.stage(&path, later.clone()).await.0, 202);
        let staged = client.get(&format!("{path}/staged")).await;
        // nor can one that is refused have others activate what it wants, or not what they want
        let mut stranger = unit.connect("192.0.2.8:1234");
        let cancel = json!({ "activation": { "mode": null } });
        let other = SDP.replace("239.1.2.3", "239.4.4.4");
        let mut quiet = with_sdp(&other);
        quiet.as_object_mut().unwrap().remove("activation");
        for request in [with_sdp(&other), quiet, later, cancel] {
            assert_eq!(stranger.stage(&path, request).await.0, 403);
        }
        assert_eq!(client.get(&format!("{path}/staged")).await, staged);
        sleep(Duration::from_secs(10)).await;
        assert_eq!(unit.take_calls().len(), 3);
        assert_eq!(*unit.asked.sdp.borrow(), SDP);
    });
}

#[test]
fn requests_for_one_receiver_wait_for_each_other() {
    run(async {
        let unit = Unit::new();
        unit.asked.delay.set(Duration::from_secs(1));
        let (mut one, mut two) = (unit.client(), unit.client());
        let path = one.path("receivers").await;
        let connect = one.stage(&path, with_sdp(SDP));
        let disconnect = async {
            sleep(Duration::from_millis(10)).await;
            let mut three = unit.client();
            let before = three.only("receivers").await;
            let disconnect = two.stage(&path, now(false));
            let look = async {
                // it has its stream, but does not receive it yet
                sleep(Duration::from_millis(1500)).await;
                let active = three.get(&format!("{path}/active")).await;
                assert_eq!(active["master_enable"], false);
                assert_eq!(three.only("receivers").await, before);
            };
            tokio::join!(disconnect, look).0
        };
        let (connected, disconnected) = tokio::join!(connect, disconnect);
        assert_eq!((connected.0, disconnected.0), (200, 200));
        let calls = unit.take_calls();
        assert_eq!(
            calls[2..4],
            ["set_started Input(0) true", "disconnect Input(0)"]
        );

        // one that takes too long is given up
        unit.asked.delay.set(Duration::from_secs(60));
        let (code, error) = one.stage(&path, with_sdp(SDP)).await;
        assert_eq!((code, &error["debug"]), (500, &json!("DeviceError")));
    });
}

/// Registries, by name, all of which are played by one test.
#[derive(Clone, Default)]
struct Network(Rc<RefCell<BTreeMap<String, Service>>>);

#[derive(Default)]
struct Service {
    /// What each request was.
    requests: Vec<(String, Value)>,
    /// What it has, by path.
    has: BTreeMap<String, Value>,
    is_broken: bool,
    /// The type of resource that it refuses, and with what status.
    refusing: Option<(&'static str, u16)>,
}

impl Network {
    fn add(&self, name: &str) {
        let known = self.0.borrow_mut().insert(name.into(), Service::default());
        assert!(known.is_none());
    }

    fn edit<T>(&self, name: &str, act: impl FnOnce(&mut Service) -> T) -> T {
        act(self.0.borrow_mut().get_mut(name).unwrap())
    }

    /// What was asked since this was last called, without the part that is always the same.
    fn take(&self, name: &str) -> Vec<String> {
        let requests = self.edit(name, |service| std::mem::take(&mut service.requests));
        requests.into_iter().map(|(what, _)| what).collect()
    }
}

impl Service {
    fn answer(&mut self, method: &str, path: &str, body: &str) -> u16 {
        let path = path.strip_prefix("/x-nmos/registration/v1.3/").unwrap();
        let body: Value = serde_json::from_str(body).unwrap_or_default();
        let kind = body["type"].as_str().unwrap_or_default();
        let id = path.rsplit('/').next().unwrap();
        let what = match method {
            "POST" if !kind.is_empty() => format!("{method} {kind}"),
            _ => format!("{method} {}", path.strip_suffix(id).unwrap()),
        };
        self.requests.push((what, body.clone()));
        if self.is_broken {
            return 500;
        }
        if let Some((_, code)) = self.refusing.filter(|refused| refused.0 == kind) {
            return code;
        }
        if matches!(kind, "source" | "sender" | "receiver")
            && !self
                .has
                .contains_key(body["data"]["device_id"].as_str().unwrap())
        {
            return 400;
        }
        match method {
            "DELETE" => {
                self.has.remove(id).unwrap();
                204
            }
            "POST" if kind.is_empty() => match self.has.contains_key(id) {
                true => 200,
                false => 404,
            },
            _ => {
                let id = body["data"]["id"].as_str().unwrap().to_string();
                match self.has.insert(id, body["data"].clone()) {
                    Some(_) => 200,
                    None => 201,
                }
            }
        }
    }
}

impl Connect for Network {
    type Stream = FromTokio<DuplexStream>;
    type Error = io::Error;

    async fn connect(&self, host: &str, _port: u16) -> io::Result<Self::Stream> {
        if !self.0.borrow().contains_key(host) {
            return Err(io::ErrorKind::NotFound.into());
        }
        let (ours, mut theirs) = duplex(1 << 16);
        let (network, host) = (self.clone(), host.to_string());
        spawn_local(async move {
            let (head, body) = read_message(&mut theirs).await.unwrap();
            let mut words = head.split(' ');
            let (method, path) = (words.next().unwrap(), words.next().unwrap());
            let code = network.edit(&host, |service| service.answer(method, path, &body));
            let answer = format!("HTTP/1.1 {code} X\r\nContent-Length: 0\r\n\r\n");
            theirs.write_all(answer.as_bytes()).await.unwrap();
        });
        Ok(FromTokio::new(ours))
    }
}

const EVERYTHING: [&str; 6] = [
    "POST node",
    "POST device",
    "POST source",
    "POST flow",
    "POST sender",
    "POST receiver",
];
const BEAT: &str = "POST health/nodes/";

fn keep_registered(unit: &Unit, registries: &Registries, network: &Network) {
    let (node, registries, network) = (unit.node.clone(), registries.clone(), network.clone());
    spawn_local(async move {
        let clock = TokioClock::default();
        node.register(&registries, &network, &clock).await
    });
}

const MOMENT: Duration = Duration::from_millis(1);

#[test]
fn a_node_is_registered_and_says_that_it_is_there() {
    run(async {
        let (unit, network) = (Unit::new(), Network::default());
        network.add("a");
        let registries = Registries::default();
        keep_registered(&unit, &registries, &network);
        sleep(MOMENT).await;
        assert!(!unit.node.is_registered());
        registries.set([Registry::new("a", 80)]);
        sleep(MOMENT).await;
        assert_eq!(network.take("a"), EVERYTHING);
        assert!(unit.node.is_registered());
        sleep(Duration::from_secs(15)).await;
        assert_eq!(network.take("a"), [BEAT; 3]);

        // only what is different is said
        let mut client = unit.client();
        let path = client.path("receivers").await;
        client.stage(&path, with_sdp(SDP)).await;
        sleep(MOMENT).await;
        let requests = network.edit("a", |service| std::mem::take(&mut service.requests));
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].1["data"], client.only("receivers").await);

        // it has been forgotten
        network.edit("a", |service| service.has.clear());
        sleep(Duration::from_secs(5)).await;
        let requests = network.take("a");
        assert_eq!(requests[0], BEAT);
        assert_eq!(requests[1..], EVERYTHING);

        unit.node.unregister(&network, &TokioClock::default()).await;
        assert!(network.edit("a", |service| service.has.is_empty()));
        assert_eq!(network.take("a")[5], "DELETE resource/nodes/");
    });
}

#[test]
fn what_a_registry_had_before_is_replaced() {
    run(async {
        let (unit, network) = (Unit::new(), Network::default());
        network.add("a");
        let id = unit.node.id().to_string();
        network.edit("a", |service| service.has.insert(id, json!({})));
        keep_registered(&unit, &Registries::new([Registry::new("a", 80)]), &network);
        sleep(MOMENT).await;
        let requests = network.take("a");
        assert_eq!(requests[..2], ["POST node", "DELETE resource/nodes/"]);
        assert_eq!(requests[2..], EVERYTHING);
    });
}

#[test]
fn another_registry_is_used_when_one_fails() {
    run(async {
        let (unit, network) = (Unit::new(), Network::default());
        network.add("a");
        network.add("b");
        let registry = |name: &str, priority| Registry {
            priority,
            ..Registry::new(name, 80)
        };
        let all = [registry("b", 20), registry("a", 10), registry("missing", 0)];
        let registries = Registries::new([registry("a", 10)]);
        keep_registered(&unit, &registries, &network);
        sleep(MOMENT).await;
        assert_eq!(network.take("a"), EVERYTHING);
        // these are only found later, and it stays with the one that it has
        registries.set(all);
        sleep(MOMENT).await;
        assert!(network.take("a").is_empty() && network.take("b").is_empty());

        // which has been told by the first what that has
        let has = network.edit("a", |service| {
            service.is_broken = true;
            service.has.clone()
        });
        network.edit("b", |service| service.has = has);
        sleep(Duration::from_secs(5)).await;
        assert_eq!(network.take("b")[0], BEAT);
        assert!(!network.take("b").contains(&"POST node".into()));
        assert!(unit.node.is_registered());

        // when none answers they are all tried again, less and less often
        network.edit("b", |service| service.is_broken = true);
        sleep(Duration::from_secs(6)).await;
        assert!(!unit.node.is_registered());
        network.take("a");
        sleep(Duration::from_secs(120)).await;
        assert!((4..12).contains(&network.take("a").len()));
        network.edit("a", |service| service.is_broken = false);
        sleep(Duration::from_secs(31)).await;
        assert!(unit.node.is_registered());
    });
}

#[test]
fn what_a_registry_refused_is_offered_again() {
    run(async {
        let (unit, network) = (Unit::new(), Network::default());
        network.add("a");
        // it is too busy, but not for long
        network.edit("a", |service| service.refusing = Some(("device", 429)));
        keep_registered(&unit, &Registries::new([Registry::new("a", 80)]), &network);
        sleep(MOMENT).await;
        assert_eq!(network.take("a")[..2], EVERYTHING[..2]);
        assert!(!network.edit("a", |service| service.has.len() > 1));
        network.edit("a", |service| service.refusing = None);
        sleep(Duration::from_secs(2)).await;
        assert_eq!(network.edit("a", |service| service.has.len()), 6);

        // it does not like the device, and so none of what that has
        network.edit("a", |service| {
            service.has.clear();
            service.refusing = Some(("device", 400));
        });
        sleep(Duration::from_secs(6)).await;
        assert_eq!(network.edit("a", |service| service.has.len()), 2); // the node and the flow
        network.edit("a", |service| service.refusing = None);
        network.take("a");
        sleep(Duration::from_secs(20)).await;
        assert_eq!(network.take("a"), [BEAT; 4]);
        unit.device.device_manager().device_name.set("New".into());
        sleep(MOMENT).await;
        assert_eq!(network.edit("a", |service| service.has.len()), 6);
    });
}

#[test]
fn a_stream_that_the_device_chose_is_shown() {
    run(async {
        let unit = Unit::new();
        let mut client = unit.client();
        let mut controller = Controller::connect(&unit.device);
        unit.endpoints
            .set_flow(Endpoint::Input(0), Some(flow([239, 7, 7, 7])));
        let start = (1u32, MediaStreamEndpointCommand::ConnectAndStart);
        let _: () = controller
            .call(APPLICATION, (3, 27), 2, start)
            .await
            .unwrap();
        let path = client.path("receivers").await;
        let active = client.get(&format!("{path}/active")).await;
        assert_eq!(active["master_enable"], true);
        assert_eq!(active["transport_params"][0]["multicast_ip"], "239.7.7.7");
        unit.take_calls();
        assert_eq!(client.stage(&path, now(true)).await.0, 200);
        assert!(unit.take_calls().is_empty());
    });
}
