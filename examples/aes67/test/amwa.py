#!/usr/bin/env python3
"""Runs suites of AMWA's NMOS Testing Tool against the device:

    test/amwa.py target/debug/ferroca-aes67 <nmos-testing> [suite...]

The device has to have been built with `--features nmos`. The tool is a checkout of
https://github.com/AMWA-TV/nmos-testing with its requirements installed for the Python that this is
run with. It has to have fetched the specifications, as it does when it is run by itself. This has it do
just that, in its directory:

    python -c 'from nmostesting.NMOSTesting import init_spec_cache as fetch; fetch()'

Every suite has network namespaces of its own, so they run at once, and need neither root nor a
network.
"""

import json, os, shutil, subprocess, sys, tempfile, time, urllib.request
from two_devices import another_namespace

# those of nodes, with the versions of the APIs that each is about
SUITES = {
    "IS-04-01": ("v1.3",),
    "IS-04-03": ("v1.3",),
    "IS-05-01": ("v1.1",),
    "IS-05-01/v1.2": ("v1.2",),
    "IS-05-02": ("v1.3", "v1.1"),
}
HERE, THERE = "192.0.2.1", "192.0.2.2"
GROUP = "239.69.70.1"
# AES70 has no way to change where an output sends, which is what these do
IMPOSSIBLE = {("IS-05-02", "test_10"), ("IS-05-02", "test_11")}


def enable_sender():
    """Without which it has no SDP to be tested."""
    senders = f"http://{THERE}:8080/x-nmos/connection/v1.1/single/senders"
    for _ in range(100):
        try:
            [sender] = json.load(urllib.request.urlopen(senders, timeout=1))
            break
        except OSError:
            time.sleep(0.05)
    request = {"master_enable": True, "activation": {"mode": "activate_immediate"}}
    urllib.request.urlopen(urllib.request.Request(
        f"{senders}/{sender}staged", json.dumps(request).encode(), method="PATCH"), timeout=5)


def run_suite(suite, program, tool, output):
    """In a network namespace that has nothing else in it."""
    with another_namespace() as inside:
        for name, address, where in ("cable1", HERE, []), ("cable2", THERE, inside):
            for command in ("link set lo up", f"address add {address}/24 dev {name}", f"link set {name} up",
                            f"route add default via {address}"):
                subprocess.run([*where, "ip", *command.split()], check=True)
        device = subprocess.Popen(inside + [program, "--send-to", GROUP, "cable2"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            config = f"{tool}/nmostesting/UserConfig.py"
            if os.path.exists(config):
                os.remove(config)  # and not write to it, as it is a link to whoever's this is
            with open(config, "w") as file:
                file.write(f"from . import Config as CONFIG\nCONFIG.MULTICAST_STREAM_TARGET = '{GROUP}'\n")
            enable_sender()
            versions = SUITES[suite]
            count = len(versions)
            command = [sys.executable, "nmos-test.py", "suite", suite.split("/")[0], "--host", *[THERE] * count,
                       "--port", *["8080"] * count, "--version", *versions, "--output", output]
            done = subprocess.run(command, cwd=tool, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
            if not os.path.exists(output):
                print(done.stdout[-3000:], flush=True)  # which is why
        finally:
            device.kill()


def main(program, tool, *suites):
    program, tool = os.path.abspath(program), os.path.abspath(tool)
    has_failed = False
    with tempfile.TemporaryDirectory(dir=os.path.dirname(tool)) as folder:
        running = {}
        for suite in suites or SUITES:
            copy = f"{folder}/{suite.replace('/', '-')}"
            output = copy + ".json"
            # it resets the specifications' files when it starts, so two cannot share them
            shutil.copytree(tool, copy, copy_function=os.link, symlinks=True)
            command = [sys.executable, os.path.abspath(__file__), "--suite", suite, program, copy, output]
            running[suite] = output, subprocess.Popen(["unshare", "-rn", *command])
        for suite, (output, process) in running.items():
            process.wait()
            try:
                with open(output) as file:
                    results = json.load(file)["results"]
            except FileNotFoundError:
                results = []
            for result in results:
                if (suite, result["name"]) in IMPOSSIBLE and result["state"] == "Fail":
                    result["state"] = "Impossible"
            states = [result["state"] for result in results]
            print(f"{suite}: " + (", ".join(f"{states.count(state)} {state}" for state in sorted(set(states))) or "no results"))
            has_failed |= "Pass" not in states or "Fail" in states
            for result in results:
                if result["state"] not in ("Pass", "Not Applicable", "Test Disabled"):
                    print(f"  {result['state']}: {result['name']}: {result['detail']}")
    return has_failed


if __name__ == "__main__":
    if sys.argv[1] == "--suite":
        run_suite(*sys.argv[2:])
    else:
        sys.exit(main(*sys.argv[1:]))
