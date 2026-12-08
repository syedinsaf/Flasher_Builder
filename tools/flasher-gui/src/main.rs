#![cfg_attr(all(not(debug_assertions), not(test)), windows_subsystem = "windows")]

mod docs;
mod icons;
mod state;
mod theme;
mod views;

use std::env;
use std::path::PathBuf;
use std::time::Duration;

use flasher_worker::http::init_tls_and_encoding;
use iced::{Size, Subscription, Theme, time, window};

use crate::state::{AppState, Message, run_smoke_test};

fn theme(_state: &AppState) -> Theme {
    theme::studio_theme()
}

fn subscription(state: &AppState) -> Subscription<Message> {
    let poll = time::every(Duration::from_millis(50)).map(|_| Message::PollTick);
    if state.is_animating() {
        let anim = window::frames().map(|_| Message::AnimFrame);
        Subscription::batch([poll, anim])
    } else {
        poll
    }
}

fn parse_cli() -> (bool, Option<PathBuf>) {
    let mut smoke = false;
    let mut test_output = None;
    let args: Vec<String> = env::args().collect();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--smoke-test" => smoke = true,
            "--test-output" => {
                i += 1;
                test_output = args.get(i).map(PathBuf::from);
            }
            _ => {}
        }
        i += 1;
    }
    (smoke, test_output)
}

fn main() -> iced::Result {
    init_tls_and_encoding();
    let (smoke, test_output) = parse_cli();
    if smoke {
        let out = test_output
            .unwrap_or_else(|| env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        if let Err(err) = run_smoke_test(&out) {
            eprintln!("ERROR: {err}");
            std::process::exit(1);
        }
        return Ok(());
    }

    iced::application(AppState::boot, AppState::update, views::view)
        .title("Flasher Builder Studio")
        .theme(theme)
        .font(include_bytes!("../assets/fonts/Inter-Regular.ttf").as_slice())
        .font(include_bytes!("../assets/fonts/Inter-Medium.ttf").as_slice())
        .font(include_bytes!("../assets/fonts/Inter-SemiBold.ttf").as_slice())
        .font(include_bytes!("../assets/fonts/Inter-Bold.ttf").as_slice())
        .font(include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf").as_slice())
        .font(include_bytes!("../assets/fonts/JetBrainsMono-Bold.ttf").as_slice())
        .default_font(theme::FONT_REGULAR)
        .subscription(subscription)
        .window(window::Settings {
            size: Size::new(1280.0, 820.0),
            min_size: Some(Size::new(1100.0, 720.0)),
            position: window::Position::Centered,
            ..Default::default()
        })
        .antialiasing(true)
        .run()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::docs::DocState;
    use crate::state::{AppState, parse_step_progress};

    #[test]
    fn parses_step_progress() {
        assert_eq!(parse_step_progress("STEP 1/5 Preparing"), Some(1));
        assert_eq!(parse_step_progress("  STEP 4 / 5 Packaging"), Some(4));
        assert_eq!(parse_step_progress("STEP 6/5 Out of range"), None);
        assert_eq!(parse_step_progress("No step marker"), None);
    }

    #[test]
    fn loads_documentation_and_searches() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let mut docs = DocState::load_root(root);
        assert!(!docs.topics.is_empty());
        assert!(!docs.content.items().is_empty());
        assert!(docs.update_search("bloat").is_some());
        assert!(!docs.matches.is_empty());
    }

    #[test]
    fn validates_x9u_abl_and_bloat_gates() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        if !root.join(".github/workflows/build_tools.yml").is_file() {
            return;
        }
        let mut state = AppState::new(root).expect("load state");
        state.set_device(String::from("Oneplus 13"));
        assert!(state.needs_bloat());
        let x9u_name = state
            .devices
            .iter()
            .find(|d| state.catalog.devices.get(*d).map(String::as_str) == Some("X9U"))
            .expect("OPPO Find X9 Ultra / X9U")
            .clone();
        state.set_device(x9u_name);
        state.bloat_scanning = false;
        state.bloat_ready = true;
        state.source_mode = 1;
        state.ota_text = String::from("https://example.com/ota.zip");
        state.abl_choice = -1;
        assert!(state.build_requirements_error().is_some());
        state.abl_choice = 0;
        assert!(state.build_requirements_error().is_none());
    }
}
