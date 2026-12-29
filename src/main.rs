//! linux-pogue: runs a Linux game that is there already, with Pogue's title bar and in-game menu around it.
mod appimage;
mod canvas;
mod desk;
mod elf;
mod engine;
mod info;
mod json;
mod pads;
mod run;
mod saves;
mod squash;
mod tree;
mod unread;

use json::Json;
use std::path::PathBuf;

const VERSION: &str = match option_env!("LINUX_POGUE_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

const USAGE: &str = "\
linux-pogue runs Linux games.

  linux-pogue info PATH                the games at PATH, as JSON, without starting them
      --icons FOLDER       writes their pictures there
  linux-pogue saves PATH               where the game keeps its saves, as JSON
  linux-pogue settings                 what --set takes, as JSON
  linux-pogue controllers              the controllers plugged in, as JSON
  linux-pogue launch PATH [OPTION...]  runs a game until it is closed
      --title NAME         its name in the title bar
      --program FILE       the program to start, of a folder that has several
      --allow-run          makes a file that may not be run yet a program
      --dir FOLDER         the folder it is started in; else its own
      --arg TEXT           something to tell the game; once for each
      --env NAME=VALUE     a variable for the game; once for each
      --player DEVICE=N    a controller's id, or keyboard, that works the menu
      --only-players       other devices don't
      --windowed           asks the game for a window
      --set NAME=VALUE     a setting
  linux-pogue version
  linux-pogue update                   gets the newest release and puts it in this one's place
";

/// Why something couldn't be done: a code that never changes, and what it means in English.
pub struct Problem {
    pub code: &'static str,
    pub message: String,
}

impl Problem {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Problem { code, message: message.into() }
    }
}

struct Setting {
    name: &'static str,
    values: &'static [&'static str],
    about: &'static str,
}

const SETTINGS: [Setting; 4] = [
    Setting { name: "home", values: &["player", "own"], about: "own: the game has a home folder of its own in the data folder, so its saves are there" },
    Setting { name: "window", values: &["game", "full_screen", "window"], about: "game: as the game has it" },
    Setting { name: "window_system", values: &["auto", "any"], about: "any: the game may take Wayland, and then has no title bar or menu" },
    Setting { name: "appimage", values: &["auto", "unpack"], about: "unpack: AppImages are unpacked to the data folder even where FUSE works" },
];

fn set(options: &mut run::Options, text: &str) -> Result<(), Problem> {
    let wrong = |why: String| Problem::new("bad-setting", why);
    let (name, value) = text.split_once('=').ok_or_else(|| wrong(format!("--set takes NAME=VALUE, not {text}")))?;
    let setting = SETTINGS.iter().find(|s| s.name == name).ok_or_else(|| wrong(format!("there is no setting {name}")))?;
    let at = setting.values.iter().position(|v| *v == value).ok_or_else(|| wrong(format!("{name} is one of {}, not {value}", setting.values.join(", "))))?;
    match name {
        "home" => options.own_home = at == 1,
        "window" => options.full = [None, Some(true), Some(false)][at],
        "window_system" => options.any_window = at == 1,
        _ => options.mount = at == 0,
    }
    Ok(())
}

fn print_settings() {
    let mut all: Vec<Json> = SETTINGS.iter().map(|s| Json::Object(vec![
        ("name", s.name.into()), ("default", s.values[0].into()), ("values", s.values.to_vec().into()), ("about", s.about.into()),
    ])).collect();
    all.push(Json::Object(vec![
        ("name", "--only-players".into()), ("default", "off".into()), ("option", true.into()),
        ("about", "Devices that --player doesn't name don't work the menu, the keyboard and mouse included".into()),
    ]));
    Json::List(all).print();
}

fn main() {
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
    std::process::exit(match act(std::env::args().skip(1).collect()) {
        Ok(true) => 0,
        Ok(false) => {
            eprint!("{USAGE}");
            2
        }
        Err(problem) => {
            run::log(&problem.message);
            Json::Object(vec![("error", Json::Object(vec![("code", problem.code.into()), ("message", problem.message.into())]))]).print();
            1
        }
    });
}

/// False: that isn't how it is used.
fn act(args: Vec<String>) -> Result<bool, Problem> {
    let mut args = args.into_iter();
    let Some(command) = args.next() else { return Ok(false) };
    let mut launch = run::Launch::default();
    let (mut paths, mut icons): (Vec<PathBuf>, Option<PathBuf>) = (vec![], None);
    while let Some(arg) = args.next() {
        if !arg.starts_with("--") {
            paths.push(arg.into());
            continue;
        }
        match arg.as_str() {
            "--allow-run" => launch.allow_run = true,
            "--only-players" => launch.players.only = true,
            "--windowed" => launch.options.full = Some(false),
            _ => {
                let Some(value) = args.next() else { return Ok(false) };
                match arg.as_str() {
                    "--title" => launch.title = value,
                    "--program" => launch.program = Some(value.into()),
                    "--dir" => launch.folder = Some(value.into()),
                    "--arg" => launch.args.push(value),
                    "--icons" => icons = Some(value.into()),
                    "--set" => set(&mut launch.options, &value)?,
                    "--env" => match value.split_once('=').filter(|(n, _)| !n.is_empty()) {
                        Some((name, value)) => launch.env.push((name.into(), value.into())),
                        None => return Err(Problem::new("bad-setting", format!("--env takes NAME=VALUE, not {value}"))),
                    },
                    "--player" => match value.rsplit_once('=').filter(|(d, n)| !d.is_empty() && n.parse().is_ok_and(|n: u32| (1..=8).contains(&n))) {
                        Some((device, _)) => launch.players.named.push(device.into()),
                        None => return Err(Problem::new("bad-player", format!("--player takes DEVICE=N, with N from 1 to 8, not {value}"))),
                    },
                    _ => return Ok(false),
                }
            }
        }
    }
    match (command.as_str(), &paths[..]) {
        ("version", []) => println!("{VERSION}"),
        ("update", []) if std::env::args_os().count() == 2 => std::process::exit(pogue_update::update("linux-pogue", VERSION)),
        ("settings", []) => print_settings(),
        ("controllers", []) => pads::print(),
        ("info", [path]) => info::print(path, icons.as_deref())?,
        ("saves", [path]) => saves::print(path, &launch.options.home())?,
        ("launch", [path]) => {
            launch.path = path.clone();
            run::launch(launch)?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}
