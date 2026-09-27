mod vban;
mod recv;
mod receive_order;
mod transmit;
mod output;
mod diagnostics;
#[cfg(windows)]
mod windows_output;

extern crate portaudio;

use clap::Parser;
use portaudio::PortAudio;

#[derive(Parser, Debug)]
#[command(author, version, about)]
struct Args {
    /// Stream name
    #[arg(short, long, default_value = "Stream1")]
    stream_name: String,

    #[arg(short, long, default_value = "0.0.0.0:6980")]
    bind_ip: String,

    #[arg(short, long)]
    transmit_ip: Option<String>,

    /// Report receive/playback diagnostics to stderr every 5 seconds
    #[arg(long, conflicts_with = "transmit_ip")]
    diagnostics: bool,
}


// windows (portaudio specifically) needs user32 for some reason.
#[cfg_attr(target_os = "windows", link(name = "user32"))]
extern {}

fn main() {
    let args = Args::parse();

    println!("vban-mini started");
    println!("bind ip: {}", args.bind_ip);

    if args.transmit_ip.is_none() {
        println!("receive mode: using the system default audio output");

        let mut s = recv::ReceiveStream::new(args.stream_name, args.bind_ip, args.diagnostics);
        match s {
            Ok(ref mut rs) => {
                rs.do_receive();
            }
            Err(ref e) => {
                panic!("{}", e)
            }
        }
    } else {
        let pa = PortAudio::new().expect("couldn't open portaudio");
        let def_out = pa.default_input_device().expect("no default audio input device");
        let out_info = pa.device_info(def_out).unwrap();

        println!("transmit mode: here's the device we're opening up: {out_info:#?}");

        let mut s = transmit::TransmitStream::new(args.stream_name, args.bind_ip);
        match s {
            Ok(ref mut ts) => {
                ts.do_send(pa, args.transmit_ip.unwrap());
            }
            Err(ref e) => {
                panic!("{}", e)
            }
        }
    }
}
