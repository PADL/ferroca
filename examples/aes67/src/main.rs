//! Sends an AES67 stream and receives another.
//!
//! What it does with them it is told on its standard input, for now: OCA comes next.

mod engine;

use engine::{Config, End, Engine};
use std::error::Error;
use std::io::{self, BufRead, Write};
use std::{env, fs, process};

const USAGE: &str = "\
usage: ferroca-aes67 [options] <interface>

  --send-to <address[:port]>   where the output goes (239.69.70.1:5004)
  --channels <n>               in each stream (2)
  --link-offset <ms>           how long after a sample's time it is played (5)
  --record <file>              write what the input plays, as raw 32-bit samples
  --tone                       send 1 kHz, rather than samples that say which they are

then, a line at a time:

  input|output configure <SDP file>
  input|output connect|start|stop|disconnect|status
  output sdp";

const RATE: u32 = 48_000;

fn options(mut args: impl Iterator<Item = String>) -> Result<Config, Box<dyn Error>> {
    let mut config = Config {
        interface: String::new(),
        destination: "239.69.70.1".into(),
        port: 5004,
        recording: None,
        link_offset: 5 * RATE / 1000,
        channels: 2,
        is_tone: false,
    };
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} what?"));
        match arg.as_str() {
            "--send-to" => {
                let value = value()?;
                let (address, port) = value.split_once(':').unwrap_or((&value, "5004"));
                config.destination = address.into();
                config.port = port.parse()?;
            }
            "--channels" => config.channels = value()?.parse()?,
            "--link-offset" => {
                let ms: u32 = value()?.parse()?;
                if !(2..=1000).contains(&ms) {
                    return Err("the link offset can be 2 to 1000 ms".into());
                }
                config.link_offset = ms * RATE / 1000;
            }
            "--record" => config.recording = Some(value()?),
            "--tone" => config.is_tone = true,
            _ if arg.starts_with('-') || !config.interface.is_empty() => {
                return Err(format!("what is {arg}?").into());
            }
            _ => config.interface = arg,
        }
    }
    if config.interface.is_empty() {
        return Err("which interface?".into());
    }
    Ok(config)
}

fn obey(engine: &Engine, line: &str) -> Result<(), Box<dyn Error>> {
    let words: Vec<_> = line.split_whitespace().collect();
    let end = match words.first() {
        Some(&"input") => End::Input,
        Some(&"output") => End::Output,
        _ => return Err("input or output?".into()),
    };
    match words[1..] {
        ["configure", path] => engine.configure(end, &fs::read_to_string(path)?)?,
        ["connect"] => engine.connect(end)?,
        ["start"] => engine.set_started(end, true)?,
        ["stop"] => engine.set_started(end, false)?,
        ["disconnect"] => engine.disconnect(end),
        ["status"] => println!("{:?}", engine.status(end)),
        ["sdp"] if end == End::Output => print!("{}", engine.sdp().ok_or("not connected")?),
        _ => return Err("do what?".into()),
    }
    Ok(())
}

fn run(config: &Config) -> Result<(), Box<dyn Error>> {
    let engine = Engine::open(config)?;
    if !engine.is_realtime() {
        eprintln!("without realtime priority: audio may break up when the machine is busy");
    }
    if config.recording.is_some() {
        println!("recording from sample {}", engine.recorded_from());
    }
    println!("ready");
    for line in io::stdin().lock().lines() {
        match obey(&engine, &line?) {
            Ok(()) => println!("ok"),
            Err(error) => println!("error: {error}"),
        }
        io::stdout().flush()?;
    }
    Ok(())
}

fn main() {
    let config = options(env::args().skip(1)).unwrap_or_else(|error| {
        eprintln!("{error}\n\n{USAGE}");
        process::exit(2);
    });
    if let Err(error) = run(&config) {
        eprintln!("{error}");
        process::exit(1);
    }
}
