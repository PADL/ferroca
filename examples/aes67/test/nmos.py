#!/usr/bin/env python3
"""Runs two of the device on a cable between them, connects them with NMOS, and checks every sample
that each one plays:

    unshare -rn test/nmos.py target/debug/ferroca-aes67

The device has to have been built with `--features nmos`. This also plays the registry that they
are told to use. See two_devices.py for how the samples are checked.
"""

import http.server, json, os, sys, threading, time, urllib.error, urllib.request
from two_devices import (CONNECT_AND_START, INPUT, OK, RATE, READY, RUNNING, SET_READY,
                         check, main, soon)

REGISTRY = ("192.0.2.1", 8010)
PREFIX = "/x-nmos/registration/v1.3/"


class Registry(http.server.BaseHTTPRequestHandler):
    """Only as much of one as says what it was told."""

    resources, beats, order = {}, {}, []

    def answer(self, code):
        self.send_response(code)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        if self.path == PREFIX + "resource":
            body = json.loads(body)
            resource = body["data"]
            is_new = resource["id"] not in self.resources
            self.resources[resource["id"]] = resource
            self.order.append((resource["id"], body["type"]))
            return self.answer(201 if is_new else 200)
        node = self.path.rsplit("/", 1)[1]
        self.beats[node] = self.beats.get(node, 0) + 1
        self.answer(200 if node in self.resources else 404)

    def do_DELETE(self):
        self.answer(204 if self.resources.pop(self.path.rsplit("/", 1)[1], None) else 404)

    def log_message(self, *_):
        pass


class Nmos:
    """A device, as an NMOS controller has it."""

    def __init__(self, device):
        self.root = f"http://192.0.2.{device.number}:8080/x-nmos"
        self.node = self.get("node/v1.3/self")
        [self.sender] = self.get("node/v1.3/senders")
        [self.receiver] = self.get("node/v1.3/receivers")
        self.sending = f"connection/v1.1/single/senders/{self.sender['id']}"
        self.receiving = f"connection/v1.1/single/receivers/{self.receiver['id']}"

    def ask(self, path, body=None):
        """Returns the status and what came with it."""
        data = body and json.dumps(body).encode()
        request = urllib.request.Request(f"{self.root}/{path}", data, method="PATCH" if body else "GET")
        try:
            with urllib.request.urlopen(request, timeout=5) as response:
                return response.status, response.read()
        except urllib.error.HTTPError as error:
            return error.code, error.read()

    def get(self, path):
        code, body = self.ask(path)
        assert code == 200, (path, code, body)
        return json.loads(body)

    def stage(self, what, **changes):
        code, body = self.ask(f"{what}/staged", {"activation": {"mode": "activate_immediate"}, **changes})
        return code, json.loads(body)

    def do(self, name, what, **changes):
        code, body = self.stage(what, **changes)
        check(name, code in (200, 202), (code, body))

    def subscription(self):
        return self.get(f"node/v1.3/receivers/{self.receiver['id']}")["subscription"]


def test(one, two):
    for device in (one, two):
        device.connect()
    # which is not there yet when they start
    server = http.server.ThreadingHTTPServer(REGISTRY, Registry)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    nmos = {device: Nmos(device) for device in (one, two)}
    check("their IDs are not the same", nmos[one].node["id"] != nmos[two].node["id"])
    check("each is registered", soon(lambda: len(Registry.resources) == 12, 10), Registry.order)
    for this in nmos.values():
        check("each has its device's name", this.node["label"] in ("desk", "stage"), this.node["label"])
        check("a sender that is not active has no SDP", this.ask(f"{this.sending}/transportfile")[0] == 404)
        this.do("the sender is enabled", this.sending, master_enable=True)
    for device, sender in ((one, two), (two, one)):
        code, sdp = nmos[sender].ask(f"{nmos[sender].sending}/transportfile")
        # but for the address, which is given with the stream
        check("then it has the one that OCA has", code == 200 and sorted(sdp.split()) == sorted(sender.sdp().encode().split()), sdp)
        nmos[device].do("the receiver is enabled", nmos[device].receiving, master_enable=True, sender_id=nmos[sender].sender["id"],
                        transport_file={"data": sdp.decode(), "type": "application/sdp"})
        check("OCA has it running", device.state(INPUT) == (RUNNING, 0), device.state(INPUT))
        check("and it has joined the group", device.has_joined(sender.group))
        wanted = {"active": True, "sender_id": nmos[sender].sender["id"]}
        check("the node says so", nmos[device].subscription() == wanted, nmos[device].subscription())
        check("and so does the registry", soon(
            lambda: Registry.resources[nmos[device].receiver["id"]]["subscription"] == wanted))
    time.sleep(3)

    # none of these is to disturb what is playing
    this = nmos[one]
    active = this.get(f"{this.receiving}/active")
    [parameters] = active["transport_params"]
    check("what is active says where it is from", (parameters["multicast_ip"], parameters["destination_port"],
          parameters["interface_ip"]) == (two.group, 5004, "192.0.2.1"), parameters)
    film = "v=0\r\no=- 1 1 IN IP4 192.0.2.2\r\ns=-\r\nt=0 0\r\nm=video 6000 RTP/AVP 98\r\nc=IN IP4 239.69.70.9/32\r\na=rtpmap:98 raw/90000\r\n"
    unusual = two.sdp().replace(str(RATE), "44100")
    for what, changes in (
            ("a film", {"transport_file": {"data": film, "type": "application/sdp"}}),
            ("another rate", {"transport_file": {"data": unusual, "type": "application/sdp"}}),
            ("a parameter that it has not", {"transport_params": [{"fec_enabled": True}]})):
        code, body = this.stage(this.receiving, **changes)
        check(f"{what} is refused", code == 400, (code, body))
    check("and nothing is different", this.get(f"{this.receiving}/active") == active)
    time.sleep(1)

    # by a clock that both have
    at = f"{time.clock_gettime_ns(time.CLOCK_TAI) // 10**9 + 2}:0"
    later = {"mode": "activate_scheduled_absolute", "requested_time": at}
    if time.clock_gettime_ns(time.CLOCK_TAI) - time.time_ns() < 30 * 10**9:
        # this system does not know TAI, but the node takes it to be 37 seconds ahead
        later["requested_time"] = f"{time.time_ns() // 10**9 + 39}:0"
    this.do("a receiver is to be disabled later", this.receiving, master_enable=False, activation=later)
    check("it is not yet", one.state(INPUT) == (RUNNING, 0))
    code, body = this.stage(this.receiving, master_enable=True)
    check("until then it is locked", code == 423, (code, body))
    check("then it is", soon(lambda: one.state(INPUT)[0] == READY, 4) and not one.has_joined(two.group))
    check("and the node says so", this.subscription() == {"active": False, "sender_id": None}, this.subscription())

    # with OCA
    check("OCA can start it again", one.apply(INPUT, CONNECT_AND_START) == OK)
    check("the node says so", this.subscription()["active"], this.subscription())
    time.sleep(1)
    check("and disconnect it", one.apply(INPUT, SET_READY) == OK and not this.subscription()["active"])

    check("both have said that they are there", all(
        Registry.beats.get(this.node["id"], 0) > 0 for this in nmos.values()), Registry.beats)
    for device, seconds in ((one, (4, 1)), (two, (6,))):
        runs = device.close()
        shape = [(kind, length) for kind, _, length in runs]
        played = [length / RATE for kind, length in shape if kind == "right"]
        check(f"device {device.number}: every sample is the right one, in its place", all(
            kind != "wrong" for kind, _ in shape), shape)
        check(f"device {device.number}: it played {len(seconds)} times without a break", len(played) == len(seconds) and all(
            is_for > least * 0.9 for is_for, least in zip(played, seconds)), shape)
        print("    ", ", ".join(f"{length / RATE:.3f} s {'of audio' if kind == 'right' else kind}" for kind, length in shape))
        check("it is no longer registered", nmos[device].node["id"] not in Registry.resources)
    check("nor is anything of either", not Registry.resources, Registry.resources)


if __name__ == "__main__":
    sys.exit(main(os.path.abspath(sys.argv[1]), test, ("--registry", "%s:%s" % REGISTRY)))
