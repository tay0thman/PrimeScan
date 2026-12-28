// No console window next to the viewer.
#![cfg_attr(windows, windows_subsystem = "windows")]

use clap::Parser;
use eframe::{egui, egui_wgpu};
use s2p_ai::server::ServerArgs;
use s2p_view::app::{App, Options};
use s2p_view::gpu::window_setup;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

/// Live viewer for PrimeScan work folders
#[derive(Parser)]
#[command(name = "s2p-view", version)]
struct Args {
    /// Work folder written by s2p ingest
    work: Option<PathBuf>,
    /// Measure speed with a scripted camera move and show the results
    #[arg(long)]
    benchmark: bool,
}

#[derive(Parser)]
struct Server {
    #[command(flatten)]
    args: ServerArgs,
}

/// The one of Windows makes the threads of a search wait for each other.
#[global_allocator]
static MEMORY: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> ExitCode {
    // Claude Code and Codex start this same program to look at the scan.
    if std::env::args_os().nth(1).is_some_and(|a| a == "mcp") {
        let server = Server::try_parse_from(std::env::args_os().skip(1));
        return match server.map(|s| s.args.run()) {
            Ok(Ok(())) => ExitCode::SUCCESS,
            _ => ExitCode::FAILURE,
        };
    }
    let started = Instant::now();
    let args = match Args::try_parse() {
        Ok(args) => args,
        Err(e) => {
            // There is no console to print to.
            show("PrimeScan", &e.to_string(), e.use_stderr());
            return ExitCode::from(u8::from(e.use_stderr()));
        }
    };
    match run(args, started) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            show("The viewer cannot start", &e.to_string(), true);
            ExitCode::FAILURE
        }
    }
}

fn show(title: &str, text: &str, error: bool) {
    let level = if error {
        rfd::MessageLevel::Error
    } else {
        rfd::MessageLevel::Info
    };
    rfd::MessageDialog::new()
        .set_level(level)
        .set_title(title)
        .set_description(text)
        .show();
}

fn run(args: Args, started: Instant) -> eframe::Result {
    let options = Options {
        folder: args.work,

        benchmark: args.benchmark,
        started,
    };

    let native = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1500.0, 920.0])
            .with_min_inner_size([700.0, 450.0]),
        wgpu_options: egui_wgpu::WgpuConfiguration {
            wgpu_setup: window_setup(),

            ..Default::default()
        },
        ..Default::default()
    };
    keep_settings();
    eframe::run_native(
        NAME,
        native,
        Box::new(|cc| Ok(Box::new(App::new(cc, options)?))),
    )
}

/// Also names the folder with the settings.
const NAME: &str = "PrimeScan";

/// Takes over the settings from before the program got its name.
fn keep_settings() {
    let file = |name| Some(eframe::storage_dir(name)?.join("app.ron"));
    let (Some(old), Some(new)) = (file("scan2prim viewer"), file(NAME)) else {
        return;
    };
    if new.exists() || !old.exists() {
        return;
    }
    // Without them, it starts with the usual settings.
    if let Some(folder) = new.parent() {
        let _ = std::fs::create_dir_all(folder).and_then(|()| std::fs::copy(&old, &new));
    }
}
