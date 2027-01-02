//! `skynet-brain`: the SkyNet brain's session server.
//!
//! ```text
//! skynet-brain [--host 127.0.0.1] [--port 8765] [--provider fake:demo] [--decider fake]
//!              [--max-turns N] [--runs-dir DIR] [--print-port]
//! skynet-brain --version | --help
//! skynet-brain models openrouter|vercel [--refresh] [--all] [--json]
//! skynet-brain models ollama|lmstudio|vllm|openai-compatible [--json]
//! skynet-brain speech-model install|status|remove [parakeet:v3|canary:180m-flash|whisper:small|whisper:turbo]
//! skynet-brain mcp [--http 127.0.0.1:8766]
//! skynet-brain mcp setup [claude-code|codex|muse-code|cursor] [--json]
//! skynet-brain doctor [--ping] [--ping-spec SPEC]...
//! skynet-brain notes [--json] [list | add APP TEXT | replace APP OLD [NEW] | remove APP | clear]
//! skynet-brain replay [RUN.jsonl | runs/]
//! skynet-brain bench [capture|live] [--provider SPEC] [--provider-n N]
//! skynet-brain run --text TEXT [--live --private APP [--yes-live]] [--client PATH] [--seconds N]
//! ```
//!
//! Settings come from ~/.config/skynet/config.toml, ./skynet.toml (no keys,
//! endpoints or safety settings), SKYNET_* environment variables
//! (SKYNET_PROVIDER, SKYNET_<VENDOR>_BASE_URL ...), then these flags;
//! `--config PATH` replaces both files. Keys are
//! read from the vendors' usual variables (OPENAI_API_KEY ...).
//!
//! `--print-port` is for tests: it prints `PORT <n>` once listening (use
//! `--port 0` for a free port) and exits when stdin closes, like
//! `clients/scripts/fake_brain.py`.

use std::io::Read;
use std::path::PathBuf;

use skynet_brain::{Config, DEFAULT_PORT, catalog, server};

/// Set to `1` by the SkyNet app in the brain it starts (`clients/app`'s supervisor).
const APP_BRAIN_ENV: &str = "SKYNET_APP_BRAIN";

/// Every subcommand (`USAGE` lists each one).
const SUBCOMMANDS: [&str; 8] = ["models", "speech-model", "mcp", "doctor", "notes", "replay", "bench", "run"];

const USAGE: &str = "usage: skynet-brain [--config PATH] [--host 127.0.0.1] [--port 8765] [--provider vendor:model] \
                     [--decider local|fake|structured:<provider>] [--max-turns N] [--runs-dir DIR] [--print-port]\n       \
                     skynet-brain --version | -V | --help | -h\n       \
                     skynet-brain models openrouter|vercel|ollama|lmstudio|vllm|openai-compatible [--refresh] [--all] [--json]\n       \
                     skynet-brain speech-model install|status|remove [parakeet:v3|canary:180m-flash|whisper:small|whisper:turbo]\n       \
                     skynet-brain mcp [--http 127.0.0.1:8766]\n       \
                     skynet-brain mcp setup [claude-code|codex|muse-code|cursor] [--json]\n       \
                     skynet-brain doctor [--ping] [--ping-spec SPEC]...\n       \
                     skynet-brain notes [--json] [list | add APP TEXT | replace APP OLD [NEW] | remove APP | clear]\n       \
                     \x20   (replace: without NEW the note OLD is removed; an empty NEW is an error)\n       \
                     skynet-brain replay [RUN.jsonl | runs/]\n       \
                     skynet-brain bench [capture|live] [--provider SPEC] [--provider-n N]\n       \
                     skynet-brain run --text TEXT [--provider SPEC] [--decider SPEC] [--live --private APP [--yes-live]] \
                     [--client PATH] [--seconds N]";

fn main() {
    // First, before any thread starts: read and drop SKYNET_OWNER_TOKEN.
    let owner_token = skynet_brain::session::take_owner_token();
    // SKYNET_APP_BRAIN=1: the SkyNet app started this brain (its control
    // file says so, for `skynet-brain mcp`). Not passed on to programs it starts.
    let app_brain = std::env::var(APP_BRAIN_ENV).is_ok_and(|v| v == "1");
    // SAFETY: still before any other thread exists, as above.
    unsafe { std::env::remove_var(APP_BRAIN_ENV) };
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // --config PATH: that file instead of the user and working-directory ones.
    let config_path = args.iter().position(|a| a == "--config").map(|i| {
        let p = args.get(i + 1).cloned().unwrap_or_else(|| fail("--config needs a path"));
        args.drain(i..i + 2);
        std::path::PathBuf::from(p)
    });
    // Asked about before the settings are read: a config that cannot be read
    // is no reason to be unable to say what this is, or how to connect to it.
    match args.first().map(String::as_str) {
        Some("--version" | "-V") => {
            println!("skynet-brain {}", skynet_brain::cli::VERSION);
            return;
        }
        Some("--help" | "-h") => {
            println!("{USAGE}");
            return;
        }
        Some(sub) if SUBCOMMANDS.contains(&sub) && matches!(args.get(1).map(String::as_str), Some("--help" | "-h")) => {
            println!("{USAGE}");
            return;
        }
        // How to connect an agent to this very program. It prints, and does nothing else.
        Some("mcp") if args.get(1).is_some_and(|a| a == "setup") => {
            let exe = std::env::current_exe().unwrap_or_else(|e| fail(&format!("cannot tell where this program is: {e}")));
            let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
            std::process::exit(skynet_brain::cli::mcp_setup_command(&args[2..], &exe, &mut out, &mut err));
        }
        _ => {}
    }
    let mut cfg = skynet_brain::config::load_config(config_path.as_deref(), None).unwrap_or_else(|e| fail(&e));
    if args.first().map(String::as_str) == Some("speech-model") {
        // install|status|remove [model]: short lines the app reads.
        let action = args.get(1).cloned().unwrap_or_else(|| fail("speech-model install|status|remove [model]"));
        let spec = args.get(2).cloned().unwrap_or_else(|| skynet_brain::local_speech::DEFAULT.to_string());
        std::process::exit(skynet_brain::local_speech::command(&action, &spec, &mut |l| println!("{l}")));
    }
    if args.first().map(String::as_str) == Some("models") {
        args.remove(0);
        models(&cfg, &args);
        return;
    }
    if let Some(cmd) = args.first().cloned()
        && SUBCOMMANDS.contains(&cmd.as_str())
    {
        args.remove(0);
        std::process::exit(command(&cmd, cfg, args));
    }
    let (mut host, mut port, mut print_port) = ("127.0.0.1".to_string(), DEFAULT_PORT, false);
    let mut it = args.into_iter();
    while let Some(flag) = it.next() {
        let mut value = || {
            it.next().unwrap_or_else(|| {
                eprintln!("{flag} needs a value\n{USAGE}");
                std::process::exit(2)
            })
        };
        match flag.as_str() {
            "--host" => host = value(),
            "--port" => port = value().parse().unwrap_or_else(|_| fail("port must be a number")),
            "--provider" => cfg.provider = value(),
            "--decider" => cfg.decider = value(),
            "--max-turns" => cfg.max_turns = value().parse().unwrap_or_else(|_| fail("max-turns must be a number")),
            // A run log per app session in DIR (`skynet-brain replay DIR`).
            "--runs-dir" => {
                cfg.runs_dir = value();
                cfg.log_sessions = true;
            }
            "--print-port" => print_port = true,
            "--help" | "-h" => {
                println!("{USAGE}");
                return;
            }
            "--version" | "-V" => {
                println!("skynet-brain {}", skynet_brain::cli::VERSION);
                return;
            }
            other => fail(&format!("unknown argument {other}\n{USAGE}")),
        }
    }
    // Fail now on a spec no task could use (a typo, an unported vendor).
    if let Err(e) = skynet_brain::provider::get_provider(&cfg.provider, &cfg) {
        fail(&e);
    }
    if let Err(e) = skynet_brain::decider::get_decider(&cfg.decider, &cfg) {
        fail(&e);
    }
    let listener = server::bind(&host, port).unwrap_or_else(|e| fail(&e));
    let addr = listener.local_addr().unwrap_or_else(|e| fail(&e.to_string()));
    // The control channel for `skynet-brain mcp`: ~/.skynet/control-<port>.json,
    // written before the port is announced and removed on the way out.
    let hub = std::sync::Arc::new(skynet_brain::session::Hub {
        owner_token,
        ..Default::default()
    });
    let control = skynet_brain::control::start(hub.clone(), addr.port(), app_brain)
        .map_err(|e| eprintln!("skynet-brain: no control channel for MCP: {e}"))
        .ok();
    if print_port {
        println!("PORT {}", addr.port());
        std::thread::spawn(move || {
            let _ = std::io::stdin().read_to_end(&mut Vec::new());
            skynet_brain::control::remove_own();
            std::process::exit(0);
        });
    } else {
        eprintln!("skynet-brain listening on ws://{addr}/v1/session ({})", cfg.provider);
    }
    // An on-device speech model is not loaded now: it loads on the first push
    // to talk that needs it. All that happens here is a note when the selected
    // one could not run (not downloaded, or no runtime).
    if let Some(note) = skynet_brain::local_speech::at_startup(&cfg.stt) {
        eprintln!("{note}");
    }
    let served = server::serve_with(listener, cfg, hub);
    drop(control);
    if let Err(e) = served {
        fail(&e);
    }
}

/// The subcommands beside `serve`.
fn command(cmd: &str, mut cfg: Config, args: Vec<String>) -> i32 {
    use skynet_brain::{cli, mcp};
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    let flag = |name: &str| args.iter().any(|a| a == name);
    let value = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    match cmd {
        "mcp" => match value("--http") {
            None => {
                mcp::serve_stdio(cfg);
                0
            }
            Some(addr) => {
                let token = mcp::token_from_env().unwrap_or_else(|e| fail(&e));
                let listener = mcp::bind_http(&addr).unwrap_or_else(|e| fail(&e));
                eprintln!("skynet-brain mcp on http://{addr}{}", mcp::MCP_PATH);
                mcp::serve_http(listener, cfg, token);
                0
            }
        },
        "doctor" => {
            let specs: Vec<String> =
                args.windows(2).filter(|w| w[0] == "--ping-spec").map(|w| w[1].clone()).collect();
            cli::doctor(&cfg, flag("--ping") || !specs.is_empty(), &specs, &mut out)
        }
        "notes" => {
            let rest: Vec<String> = args.iter().filter(|a| *a != "--json").cloned().collect();
            cli::notes(&cfg, &rest, flag("--json"), &mut out, &mut err)
        }
        "replay" => {
            let path = args.iter().find(|a| !a.starts_with("--")).cloned().unwrap_or_else(|| "runs".into());
            cli::replay(std::path::Path::new(&path), &mut out, &mut err)
        }
        "bench" => {
            let target = args.first().filter(|a| !a.starts_with("--")).cloned().unwrap_or_else(|| "capture".into());
            let n = value("--provider-n").and_then(|v| v.parse().ok()).unwrap_or(3);
            cli::bench(&cfg, &target, value("--provider").as_deref(), n, &mut out, &mut err)
        }
        _ => {
            if let Some(p) = value("--provider") {
                cfg.provider = p;
            }
            if let Some(d) = value("--decider") {
                cfg.decider = d;
            }
            if let Some(t) = value("--max-turns") {
                cfg.max_turns = t.parse().unwrap_or_else(|_| fail("max-turns must be a number"));
            }
            let a = cli::RunArgs {
                text: value("--text").unwrap_or_default(),
                live: flag("--live"),
                yes_live: flag("--yes-live"),
                private: value("--private"),
                client: value("--client"),
                seconds: flag("--seconds").then(|| {
                    // Without a limit the run lasts until the task ends: a mistyped one must not become none.
                    value("--seconds").and_then(|s| s.parse().ok()).unwrap_or_else(|| fail("seconds must be a number"))
                }),
            };
            cli::run(cfg, a, &mut std::io::stdin().lock(), &mut out)
        }
    }
}

/// `models <vendor>`: the models that can drive the agent (images and tools)
/// from a public catalog, or what a server on this computer says it serves.
fn models(cfg: &Config, args: &[String]) {
    let Some(vendor) = args.first() else { fail(USAGE) };
    let has = |f: &str| args.iter().any(|a| a == f);
    if catalog::is_local(vendor) {
        let code = skynet_brain::cli::models_local(cfg, vendor, has("--json"), &mut std::io::stdout(), &mut std::io::stderr());
        std::process::exit(code);
    }
    let cat = catalog::load(vendor, cfg, &PathBuf::from(&cfg.data_dir), has("--refresh"), catalog::now()).unwrap_or_else(|e| fail(&e));
    let all = has("--all");
    let shown = cat.filtered(!all, !all);
    if has("--json") {
        println!("{}", catalog::to_json(&cat, &shown));
        return;
    }
    println!("{} models ({}, {})", cat.vendor, catalog::date(cat.fetched_at), cat.source);
    for m in shown {
        let tested = if m.tested { "  tested" } else { "" };
        println!("{}:{}  {}{tested}", cat.vendor, m.id, m.name);
    }
}

fn fail(msg: &str) -> ! {
    eprintln!("{msg}");
    std::process::exit(2)
}
