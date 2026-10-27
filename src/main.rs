// Craft Hub – entry point: desktop interface, CLI and MCP server.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

mod appearance;
mod backend;
mod fonts;
mod github_account;
mod i18n;
mod integrations;
mod mcp;
mod model;
mod release_label;
mod ui;
mod update_schedule;

use anyhow::{Result, bail};

fn main() {
    if let Err(error) = run() {
        eprintln!("Craft Hub: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => ui::run(None),
        Some("--screenshot") if args.len() == 2 => ui::run(args.get(1).cloned()),
        Some("--version") => {
            println!("Craft Hub {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("--help" | "help") => {
            println!(
                "Craft Hub — native manager for Craft applications\n\ncraft-hub                       Open the interface\ncraft-hub list                  Local inventory and cached releases (JSON)\ncraft-hub refresh               Check official releases (JSON)\ncraft-hub install APP TAG ASSET  Install the exact selected release\ncraft-hub install-parallel APP TAG ASSET [SOURCE_PATH] [--copy-plugins]  Install separately with a clean or copied XDG profile\ncraft-hub launch APP PATH        Launch the selected installation\ncraft-hub uninstall APP PATH     Remove the selected installation\ncraft-hub fonts                 Cached Google Fonts catalog\ncraft-hub fonts-refresh         Refresh the font catalog\ncraft-hub font-install ID       Install a font family\ncraft-hub font-uninstall ID     Remove a managed font family\ncraft-hub integrations          MCP connection status\ncraft-hub connect APP            Connect an MCP server to Codex\ncraft-hub disconnect APP         Disconnect a managed MCP server\ncraft-hub language [auto|en|ro]   Read or save the interface language\ncraft-hub mcp                    MCP stdio server\n"
            );
            println!(
                "Release checks: refresh checks only the latest stable version; refresh --prereleases opts into recent previews.\ncraft-hub releases APP [--refresh]  Read cached releases; --refresh loads this app's full history\n\nMCP clients (optional final argument to integrations/connect/disconnect):\n  codex (default; Desktop/CLI/IDE shared), claude-code, claude-desktop, kilo (shared),\n  kilo-vscode-legacy, kilo-antigravity-legacy (existing legacy settings only).\nExamples: craft-hub connect craft-hub claude-code\n          craft-hub integrations kilo"
            );
            Ok(())
        }
        Some("language") if args.len() == 1 => json(&i18n::load_preference()?),
        Some("language") if args.len() == 2 => {
            i18n::save_preference(&args[1])?;
            json(&i18n::load_preference()?)
        }
        Some("mcp") => mcp::serve(),
        Some("fonts") => json(&fonts::Fonts::new()?.cached()),
        Some("fonts-refresh") => json(&fonts::Fonts::new()?.refresh()?),
        Some("font-install") if args.len() == 2 => json(&fonts::Fonts::new()?.install(&args[1])?),
        Some("font-uninstall") if args.len() == 2 => {
            json(&fonts::Fonts::new()?.uninstall(&args[1])?)
        }
        Some(command) => {
            let backend = backend::Backend::new()?;
            match command {
                "list" => json(&backend.snapshot()?),
                "refresh" if args.len() == 1 => json(&backend.refresh(|s| eprintln!("{s}"))?),
                "refresh" if args.len() == 2 && args[1] == "--prereleases" => {
                    json(&backend.refresh_with_options(true, |s| eprintln!("{s}"))?)
                }
                "releases" if args.len() == 2 || (args.len() == 3 && args[2] == "--refresh") => {
                    let snapshot = if args.len() == 3 {
                        backend.refresh_history(&args[1], |s| eprintln!("{s}"))?
                    } else {
                        backend.snapshot()?
                    };
                    let app = snapshot
                        .apps
                        .iter()
                        .find(|a| a.id == args[1])
                        .ok_or_else(|| anyhow::anyhow!("Unknown catalog app ID"))?;
                    json(&app.releases)
                }
                "install" if args.len() == 4 => {
                    json(&backend.install(&args[1], &args[2], &args[3], |s| eprintln!("{s}"))?)
                }
                "install-parallel" if (4..=6).contains(&args.len()) => {
                    let copy_plugins = args.last().is_some_and(|v| v == "--copy-plugins");
                    let source = args
                        .get(4)
                        .filter(|v| v.as_str() != "--copy-plugins")
                        .cloned();
                    if args.len() == 6 && !copy_plugins {
                        bail!("Expected --copy-plugins after the source installation path");
                    }
                    json(&backend.install_with_options(
                        &args[1],
                        &args[2],
                        &args[3],
                        &backend::InstallOptions {
                            mode: backend::InstallMode::Parallel,
                            copy_from: source,
                            copy_plugins,
                        },
                        |s| eprintln!("{s}"),
                    )?)
                }
                "launch" if args.len() == 3 => json(&backend.launch(&args[1], &args[2])?),
                "uninstall" if args.len() == 3 => json(&backend.uninstall(&args[1], &args[2])?),
                "integrations" if args.len() == 1 => {
                    json(&integrations::status(&backend.snapshot()?))
                }
                "integrations" if args.len() == 2 => json(&integrations::status_for(
                    integrations::Client::parse(&args[1])?,
                    &backend.snapshot()?,
                )),
                "connect" if args.len() == 2 => {
                    json(&integrations::connect(&args[1], &backend.snapshot()?)?)
                }
                "disconnect" if args.len() == 2 => json(&integrations::disconnect(&args[1])?),
                "connect" if args.len() == 3 => json(&integrations::connect_for(
                    integrations::Client::parse(&args[2])?,
                    &args[1],
                    &backend.snapshot()?,
                )?),
                "disconnect" if args.len() == 3 => json(&integrations::disconnect_for(
                    integrations::Client::parse(&args[2])?,
                    &args[1],
                )?),
                _ => bail!("Unknown command or missing arguments. Use craft-hub --help."),
            }
        }
    }
}

fn json(value: &impl serde::Serialize) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}
