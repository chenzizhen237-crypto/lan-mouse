//! Shows a screen of the frontend with made-up data:
//!
//! ```sh
//! cargo run -p lan-mouse-gpui --features demo --example demo -- 01 [--dark] [--en]
//! ```
//!
//! The screens are numbered like those in `design/ui/PLAN.md`. Some more are
//! `04-manual`, `05-manual`, `06-trust`, `fingerprint`, `port`, `remove`, `off`
//! and `many`. The arrangement of the displays is also shown by `displays`, `side`
//! and `unknown`, and `drag` while a device is dragged.

use lan_mouse_gpui::demo::{Args, run};

fn main() {
    let mut args = Args {
        screen: "01".into(),
        dark: false,
        lang: None,
        size: None,
    };
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--dark" => args.dark = true,
            "--en" => args.lang = Some("en".into()),
            size if size.starts_with("--size=") => {
                let (width, height) = size[7..].split_once('x').expect("--size=880x600");
                let parse = |n: &str| n.parse().expect("a number");
                args.size = Some((parse(width), parse(height)));
            }
            screen => args.screen = screen.into(),
        }
    }
    run(args);
}
