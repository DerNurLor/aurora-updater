mod activity;
mod admin;
mod backend;
mod daemon;
mod design;
mod desktop;
mod gui;
mod lifetime;
mod model;
mod quick;
mod runtime;
mod schedule_ui;
mod shutdown;
mod source_editor;
mod transfer;

fn main() {
    let result = match std::env::args().nth(1).as_deref() {
        Some("tray-panel") => quick::run(),
        Some("daemon") => daemon::run(),

        Some("manual") => {
            let action = std::env::args().nth(2).unwrap_or_default();
            daemon::manual(&action)
        }

        Some("scheduled") => {
            let action = std::env::args().nth(2).unwrap_or_default();
            daemon::scheduled(&action)
        }

        Some("check") => model::request("check").map_err(Into::into),

        Some("status") => {
            let state: model::State = model::read("state.json");

            match serde_json::to_string_pretty(&state) {
                Ok(text) => println!("{text}"),
                Err(e) => eprintln!("{e}"),
            }

            Ok(())
        }

        Some("version") | Some("--version") => {
            println!("Aurora Update {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }

        None | Some("gui") => gui::run(),

        Some(_) => {
            eprintln!("Usage: aurora-updater [gui|daemon|check|status|version]");
            std::process::exit(2);
        }
    };

    if let Err(e) = result {
        eprintln!("Aurora: {e}");
        std::process::exit(1);
    }
}
