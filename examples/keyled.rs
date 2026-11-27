//! `cargo run --example keyled -- 64 80`: black at brightness 1 and 0 to the given device selectors (hex),
//! to find which one lights a part.

#[path = "../src/ene.rs"]
#[allow(dead_code)]
mod ene;

fn main() {
    let Some(e) = ene::Ene::open() else {
        println!("lighting controller: not found");
        return;
    };
    for arg in std::env::args().skip(1) {
        let Ok(device) = u8::from_str_radix(&arg, 16) else {
            continue;
        };
        for (brightness, zones) in [(1, 0x0F), (0, 0x0F)] {
            let ok = e.send(&ene::Report {
                device,
                effect: ene::effect::STATIC,
                brightness,
                direction: 1,
                zones,
                ..Default::default()
            });
            println!("{device:02X} bri {brightness}: {ok}");
        }
    }
}
