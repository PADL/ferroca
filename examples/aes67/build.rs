//! Compiles the engine and as much of statusbar's AES67 stack as it uses.

use std::env;
use std::path::PathBuf;

const AES67: &[&str] = &[
    "aes67/aes67_depacketizer",
    "aes67/aes67_error",
    "aes67/aes67_receiver",
    "aes67/aes67_sender",
    "aes67/aes67_socket",
    "aes67/aes67_udp_transport",
    "rtp/rtp_error",
    "rtp/rtp_frame",
    "rtp/rtp_header",
    "sap/sap_announcer",
    "sap/sap_packet",
    "sap/sap_receiver",
    "sdp/sdp_error",
    "sdp/sdp_parser",
    "sdp/sdp_writer",
];

const CORE: &[&str] = &[
    "buffer/buffer_error",
    "ieee/ieee_ethernet",
    "ip/ip_ipv4",
    "net/net_error",
    "net/net_interface_info",
];

const ENGINE: &[&str] = &["cpp/engine.cpp", "cpp/audio.cpp", "cpp/linux/platform.cpp"];

fn main() {
    println!("cargo::rerun-if-env-changed=STATUSBAR_DIR");
    println!("cargo::rerun-if-changed=cpp");
    let Some(statusbar) = env::var_os("STATUSBAR_DIR").map(PathBuf::from) else {
        println!("cargo::error=STATUSBAR_DIR is not set: see README.md");
        return;
    };
    let (aes67, core) = (statusbar.join("aes67"), statusbar.join("core"));
    for package in [&aes67, &core] {
        if !package.is_dir() {
            println!("cargo::error=there is no {}", package.display());
            return;
        }
        println!("cargo::rerun-if-changed={}", package.display());
    }

    let mut build = cc::Build::new();
    build.cpp(true).std("c++23").flag("-pthread");

    let mut stack = build.clone();
    stack.include(&aes67).include(&core).warnings(false);
    stack.files(
        AES67
            .iter()
            .map(|name| aes67.join("padl").join(format!("{name}.cpp"))),
    );
    stack.files(
        CORE.iter()
            .map(|name| core.join("statusbar").join(format!("{name}.cpp"))),
    );

    // the engine first, as it needs the stack, whose headers are not to be warned about
    build
        .include("cpp")
        .include("cpp/linux")
        .flag("-isystem")
        .flag(&aes67)
        .flag("-isystem")
        .flag(&core);
    build
        .warnings(true)
        .extra_warnings(true)
        .files(ENGINE)
        .compile("engine");
    stack.compile("statusbar");
}
