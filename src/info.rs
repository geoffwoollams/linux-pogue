//! What is at a path: an AppImage, a program, a start script or a game's folder. Everything is found out by reading;
//! nothing is ever started for it.
use crate::elf::Elf;
use crate::engine::{self, Source};
use crate::json::Json;
use crate::run::log;
use crate::squash::Squash;
use crate::Problem;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// How much of a folder is looked at.
const MOST_FILES: usize = 20_000;
const MOST_GAMES: usize = 500;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    AppImage,
    Program,
    Script,
}

/// Something in a game's folder that can be started.
#[derive(Clone, Debug)]
pub struct Choice {
    pub path: PathBuf,
    pub kind: Kind,
    /// Empty: a script's isn't known.
    pub cpu: &'static str,
    pub runs_here: bool,
    pub executable: bool,
    size: u64,
}

pub struct Game {
    /// The most likely one first.
    pub choices: Vec<Choice>,
    pub folder: PathBuf,
    /// A folder was given: the choices are what is in it.
    whole_folder: bool,
    pub name: String,
    pub version: String,
    pub engine: &'static str,
    icon: Icon,
}

enum Icon {
    None,
    File(PathBuf),
    Data(Vec<u8>),
}

impl Game {
    pub fn start(&self) -> &Choice {
        &self.choices[0]
    }

    /// The game's name as a key: small letters and digits.
    pub fn id(&self) -> String {
        let mut id = String::new();
        for c in self.name.to_lowercase().chars() {
            if c.is_alphanumeric() {
                id.push(c);
            } else if !id.is_empty() && !id.ends_with('-') {
                id.push('-');
            }
        }
        let id = id.trim_end_matches('-').to_string();
        if id.is_empty() { "game".into() } else { id }
    }

    /// Files that need leave to be run before this choice can be: itself, and for a script the programs it may start.
    pub fn locked(&self, choice: &Choice) -> Vec<PathBuf> {
        let also = |c: &&Choice| c.path == choice.path || choice.kind == Kind::Script && self.whole_folder && c.kind == Kind::Program && !c.path.is_symlink();
        let mut all: Vec<PathBuf> = self.choices.iter().filter(also).filter(|c| !c.executable).map(|c| c.path.clone()).collect();
        if !choice.executable && !all.contains(&choice.path) {
            all.push(choice.path.clone());
        }
        all
    }

    fn json(&self, icons: Option<&Path>) -> Json {
        let start = self.start();
        let choices = self.choices.iter().map(|c| {
            Json::Object(vec![
                ("path", c.path.as_path().into()),
                ("name", c.path.file_name().map(|n| n.to_string_lossy().into_owned()).into()),
                ("kind", kind(c.kind).into()),
                ("cpu", c.cpu.into()),
                ("runs_here", c.runs_here.into()),
                ("executable", c.executable.into()),
            ])
        });
        let mut all = vec![
            ("system", "linux".into()),
            ("path", start.path.as_path().into()),
            ("folder", self.folder.as_path().into()),
            ("name", self.name.as_str().into()),
            ("id", self.id().into()),
            ("version", self.version.as_str().into()),
            ("kind", kind(start.kind).into()),
            ("engine", self.engine.into()),
            ("cpu", start.cpu.into()),
            ("runs_here", start.runs_here.into()),
            ("executable", self.locked(start).is_empty().into()),
            ("choices", Json::List(choices.collect())),
        ];
        if let Some(folder) = icons {
            all.push(("icon", self.write_icon(folder).as_deref().into()));
        }
        Json::Object(all)
    }

    pub fn write_icon(&self, folder: &Path) -> Option<PathBuf> {
        let data = match &self.icon {
            Icon::None => return None,
            Icon::File(path) => engine::whole(path, 32 << 20)?,
            Icon::Data(data) => data.clone(),
        };
        let path = folder.join(format!("{}.{}", self.id(), picture(&data)?));
        std::fs::create_dir_all(folder).ok()?;
        std::fs::write(&path, data).ok()?;
        Some(path)
    }
}

fn kind(kind: Kind) -> &'static str {
    match kind {
        Kind::AppImage => "appimage",
        Kind::Program => "program",
        Kind::Script => "script",
    }
}

/// The ending for a picture's file, by what is in it.
fn picture(data: &[u8]) -> Option<&'static str> {
    let head = String::from_utf8_lossy(&data[..data.len().min(1000)]).into_owned();
    if data.starts_with(b"\x89PNG\r\n") {
        Some("png")
    } else if data.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("jpg")
    } else if head.contains("<svg") || head.contains("<!DOCTYPE svg") {
        Some("svg")
    } else {
        None
    }
}

pub fn print(path: &Path, icons: Option<&Path>) -> Result<(), Problem> {
    let games = games(path)?;
    Json::List(games.iter().map(|g| g.json(icons)).collect()).print();
    Ok(())
}

/// The one game at a path.
pub fn game(path: &Path) -> Result<Game, Problem> {
    let mut games = games(path)?;
    match games.len() {
        1 => Ok(games.remove(0)),
        0 => Err(Problem::new("not-a-program", format!("nothing in {} is a program for Linux", path.display()))),
        n => Err(Problem::new("several-games", format!("there are {n} games in {}", path.display()))),
    }
}

pub fn games(path: &Path) -> Result<Vec<Game>, Problem> {
    let missing = |e: std::io::Error| Problem::new("missing", format!("{}: {e}", path.display()));
    let path = std::path::absolute(path).map_err(missing)?;
    let about = std::fs::metadata(&path).map_err(missing)?;
    if about.is_dir() {
        let mut all = vec![];
        search(&path, 0, &mut all);
        return Ok(all);
    }
    let Some(choice) = choice(&path) else { return Err(why_not(&path)) };
    if choice.kind == Kind::AppImage {
        return Ok(vec![appimage(choice)?]);
    }
    // what is known of its folder is true of it, but it is the one that was asked for
    let folder = path.parent().unwrap_or(Path::new("/"));
    let named = known(folder, std::slice::from_ref(&choice));
    let stem = path.file_name().unwrap_or_default().to_string_lossy();
    let stem = [".x86_64", ".x86", ".arm64", ".sh", ".run", ".bin", ".i386"].iter().find_map(|e| stem.strip_suffix(e)).unwrap_or(&stem);
    let mut game = named.unwrap_or_else(|| {
        let (name, version) = tidy(stem);
        Game { choices: vec![], folder: folder.into(), whole_folder: false, name, version, engine: "", icon: Icon::None }
    });
    if matches!(game.icon, Icon::None) {
        game.icon = beside(folder, stem);
    }
    game.whole_folder = false;
    game.choices = vec![choice];
    Ok(vec![game])
}

fn why_not(path: &Path) -> Problem {
    let mut head = [0; 4];
    // (a pipe would be waited for without end)
    let read = if !path.is_file() { Ok(0) } else { std::fs::File::open(path).and_then(|mut f| f.read(&mut head)) };
    if let Err(e) = read {
        return Problem::new("missing", format!("{}: {e}", path.display()));
    }
    if head.starts_with(b"MZ") {
        return Problem::new("windows-program", format!("{} is a program for Windows", path.display()));
    }
    if head.starts_with(b"\x7fELF") {
        return Problem::new("damaged", format!("{} is a library, or damaged", path.display()));
    }
    Problem::new("not-a-program", format!("{} is not a program for Linux", path.display()))
}

/// The file as something to start, if it is that.
fn choice(path: &Path) -> Option<Choice> {
    let about = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
    let executable = about.permissions().mode() & 0o111 != 0;
    let base = Choice { path: path.into(), kind: Kind::Program, cpu: "", runs_here: true, executable, size: about.len() };
    let mut head = [0; 4];
    let mut file = engine::open(path)?;
    file.read_exact(&mut head).ok()?;
    if &head == b"\x7fELF" {
        let elf = Elf::of(&file)?;
        let kind = if elf.appimage > 0 { Kind::AppImage } else { Kind::Program };
        return (elf.program || elf.appimage > 0).then(|| Choice { kind, cpu: elf.cpu, runs_here: elf.runs_here(), ..base });
    }
    let name = path.file_name()?.to_str()?;
    let script = head.starts_with(b"#!") && (executable || name.ends_with(".sh") || !name.contains('.'));
    script.then_some(Choice { kind: Kind::Script, ..base })
}

// ---- folders

/// Names of folders a game keeps its programs in.
fn holds_programs(name: &str) -> bool {
    matches!(name.to_ascii_lowercase().as_str(), "bin" | "bin64" | "bin32" | "game" | "linux" | "linux64" | "linux32" | "x64" | "x86" | "x86_64" | "amd64"
        | "arm64" | "aarch64" | "binaries" | "bin-linux" | "linux-x86_64" | "usr" | "games" | "build" | "system")
}

/// The game in a folder, or those in the folders within it.
fn search(folder: &Path, depth: usize, all: &mut Vec<Game>) {
    let mut count = 0;
    let mut choices = vec![];
    programs(folder, 0, &mut count, &mut choices);
    let (images, mut choices): (Vec<_>, Vec<_>) = choices.into_iter().partition(|c| c.kind == Kind::AppImage);
    // each of those is a game of its own
    for image in images {
        let path = image.path.clone();
        match appimage(image) {
            Ok(game) if all.len() < MOST_GAMES => all.push(game),
            Ok(_) => return,
            Err(e) => log(&format!("{}: {}", path.display(), e.message)),
        }
    }
    if !choices.is_empty() {
        if let Some(game) = folder_game(folder, &mut choices) {
            all.push(game);
            return;
        }
    }
    if depth >= 3 {
        return;
    }
    for (_, path, _) in entries(folder).into_iter().filter(|(name, _, is_folder)| *is_folder && !name.starts_with('.')) {
        if all.len() >= MOST_GAMES {
            return;
        }
        search(&path, depth + 1, all);
    }
}

/// Names, paths, and whether each is a folder itself: a link to one isn't.
fn entries(folder: &Path) -> Vec<(String, PathBuf, bool)> {
    let mut all: Vec<_> = std::fs::read_dir(folder).into_iter().flatten().flatten()
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path(), e.file_type().is_ok_and(|t| t.is_dir()))).take(MOST_FILES).collect();
    all.sort();
    all
}

fn programs(folder: &Path, depth: usize, count: &mut usize, found: &mut Vec<Choice>) {
    for (name, path, is_folder) in entries(folder) {
        *count += 1;
        if *count > MOST_FILES {
            return;
        }
        if is_folder {
            if depth < 3 && holds_programs(&name) {
                programs(&path, depth + 1, count, found);
            }
        } else if !name.contains(".so") {
            found.extend(choice(&path));
        }
    }
}

/// How likely a file is the game itself.
fn likely(folder: &Path, name: &str, c: &Choice, largest: u64) -> i64 {
    let file = c.path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    let stem = file.split('.').next().unwrap_or("");
    let letters = |t: &str| t.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect::<String>();
    let (own, whole) = (letters(stem), letters(name));
    let mut points = 0;
    if own.len() > 2 && !whole.is_empty() {
        if own == whole {
            points += 60;
        } else if whole.contains(&own) || own.contains(&whole) {
            points += 40;
        }
    }
    if c.kind == Kind::Script && (own == whole || ["start", "run", "launch", "play"].iter().any(|w| stem == *w || stem.starts_with(&format!("{w}_")) || stem.starts_with(&format!("{w}-")) || stem.starts_with(&format!("{w}game")))) {
        // it knows what the program needs around it
        points += 110;
    }
    if c.kind == Kind::Program {
        points += 10 + (c.size * 20 / largest.max(1)) as i64;
    }
    // not the game, whatever else its name says
    let words: Vec<&str> = file.split(|c: char| !c.is_alphanumeric()).collect();
    for other in ["uninstall", "unins", "uninstaller", "install", "installer", "setup", "crashhandler", "crashpad", "crash", "reporter", "server", "ded", "dedicated", "config",
        "settings", "editor", "tool", "tools", "helper", "update", "updater", "test", "tests", "benchmark", "zsync", "ffmpeg", "xdg", "python", "convert", "compiler"] {
        if words.contains(&other) || other.len() > 5 && file.contains(other) {
            points -= 100;
            break;
        }
    }
    if !c.runs_here {
        points -= 200;
    } else if !c.cpu.is_empty() && c.cpu != std::env::consts::ARCH {
        points -= 15;
    }
    points - 8 * c.path.strip_prefix(folder).map_or(0, |p| p.components().count() as i64 - 1)
}

fn folder_game(folder: &Path, choices: &mut Vec<Choice>) -> Option<Game> {
    let (name, version) = tidy(&folder.file_name().unwrap_or_default().to_string_lossy());
    let largest = choices.iter().map(|c| c.size).max().unwrap_or(1);
    choices.sort_by_cached_key(|c| (-likely(folder, &name, c, largest), c.path.clone()));
    let mut game = known(folder, choices).unwrap_or_else(|| {
        Game { choices: vec![], folder: folder.into(), whole_folder: true, name, version, engine: "", icon: Icon::None }
    });
    if game.choices.is_empty() && choices.iter().all(|c| likely(folder, &game.name, c, largest) < -50) && choices[0].runs_here {
        return None; // an installer's or a tool's folder
    }
    // what is known to be the start goes first
    let first = game.choices.pop();
    if let Some(first) = &first {
        choices.retain(|c| c.path != first.path);
    }
    game.choices = first.into_iter().chain(choices.drain(..)).take(40).collect();
    if matches!(game.icon, Icon::None) {
        game.icon = beside(folder, &game.name);
    }
    Some(game)
}

/// A folder made with something known: its start as the only choice, the name the game gives itself, and its picture.
fn known(folder: &Path, choices: &[Choice]) -> Option<Game> {
    let game = |start: Option<Choice>, name: String, version: String, engine, icon: Option<PathBuf>| {
        let (from_folder, its_version) = tidy(&folder.file_name().unwrap_or_default().to_string_lossy());
        Some(Game {
            choices: start.into_iter().collect(), folder: folder.into(), whole_folder: true, engine,
            name: if name.trim().is_empty() { from_folder } else { name.trim().into() }, version: if version.is_empty() { its_version } else { version },
            icon: icon.filter(|i| i.is_file()).map_or(Icon::None, Icon::File),
        })
    };
    // GOG's: start.sh, and gameinfo with the name and version
    if let (Some(about), Some(start)) = (engine::text(&folder.join("gameinfo")), choices.iter().find(|c| c.path == folder.join("start.sh"))) {
        let mut lines = about.lines().map(|l| l.trim().to_string());
        let (name, version) = (lines.next().unwrap_or_default(), lines.next().unwrap_or_default());
        let inner = known(&folder.join("game"), choices).map_or("", |g| g.engine);
        return game(Some(start.clone()), name, version, inner, Some(folder.join("support/icon.png")));
    }
    // Ren'Py: NAME.sh and NAME.py beside renpy/ and game/
    if folder.join("renpy").is_dir() && folder.join("lib").is_dir() {
        if let Some(start) = choices.iter().find(|c| c.kind == Kind::Script && c.path.extension().is_some_and(|e| e == "sh") && c.path.with_extension("py").exists()) {
            let inside = folder.join("game");
            let name = engine::renpy_option(&inside, "config.name").unwrap_or_default();
            let version = engine::renpy_option(&inside, "config.version").unwrap_or_default();
            return game(Some(start.clone()), name, version, "renpy", Some(inside.join("gui/window_icon.png")));
        }
    }
    for c in choices.iter().filter(|c| c.path.parent() == Some(folder)) {
        if let Some(data) = engine::unity_data(&c.path).filter(|_| c.kind == Kind::Program) {
            let name = engine::unity(&data).map(|u| u.1).unwrap_or_default();
            // a start script of the game's own may be there for a reason, but the program is what always works
            return game(Some(c.clone()), name, String::new(), "unity", Some(data.join("Resources/UnityPlayer.png")));
        }
    }
    // Unreal: Engine/, NAME/Binaries/Linux and NAME.sh
    if folder.join("Engine").is_dir() {
        for c in choices.iter().filter(|c| c.kind == Kind::Script && c.path.parent() == Some(folder)) {
            if engine::text(&c.path).is_some_and(|t| t.contains("Binaries/Linux")) {
                let name = c.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                return game(Some(c.clone()), name, String::new(), "unreal", None);
            }
        }
    }
    // GameMaker: a program beside assets/ with the game's data
    if ["game.unx", "data.unx"].iter().any(|n| folder.join("assets").join(n).is_file()) {
        let start = choices.iter().find(|c| c.kind == Kind::Program && c.path.parent() == Some(folder)).cloned();
        return game(start, String::new(), String::new(), "gamemaker", Some(folder.join("assets/icon.png")));
    }
    // where there is a script to start it with, that is there for a reason
    let alone = |c: &Choice| Some(c.clone()).filter(|_| !choices.iter().any(|s| s.kind == Kind::Script && s.path.parent() == Some(folder)));
    for c in choices.iter().filter(|c| c.kind == Kind::Program && c.runs_here).take(8) {
        if let Some(found) = godot(&c.path) {
            return game(alone(c), found.name, found.version, "godot", None);
        }
        if Source::open(&c.path).is_some_and(|s| engine::is_love(&s)) {
            return game(alone(c), String::new(), String::new(), "love", None);
        }
    }
    None
}

/// The Godot game in a program or in NAME.pck beside it.
pub fn godot(program: &Path) -> Option<engine::Godot> {
    let own = |path: &Path| {
        let (source, elf) = (Source::open(path)?, Elf::read(path));
        let start = engine::godot_data(&source, elf.as_ref())?;
        Some(engine::godot(&source, start).unwrap_or_default())
    };
    let name = program.file_name()?.to_str()?;
    let stem = name.rsplit_once('.').map_or(name, |n| n.0);
    own(program).or_else(|| own(&program.with_file_name(format!("{stem}.pck")))).or_else(|| own(&program.with_file_name(format!("{name}.pck"))))
}

/// A picture that is likely the game's: named after it or "icon", in the folder.
fn beside(folder: &Path, name: &str) -> Icon {
    let letters = |t: &str| t.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect::<String>();
    let name = letters(name);
    let mut best: Option<(i32, PathBuf)> = None;
    for (file, path, _) in entries(folder) {
        let Some((stem, end)) = file.rsplit_once('.') else { continue };
        if !matches!(end.to_ascii_lowercase().as_str(), "png" | "svg" | "jpg") {
            continue;
        }
        let stem = letters(stem);
        let points = if stem == name { 3 } else if stem == "icon" || stem == format!("{name}icon") { 2 } else if stem.starts_with("icon") || stem == "logo" { 1 } else { continue };
        if best.as_ref().is_none_or(|b| b.0 < points) {
            best = Some((points, path));
        }
    }
    best.map_or(Icon::None, |b| Icon::File(b.1))
}

/// A file's or folder's name as a game's: without its version, the processor and "linux", and with spaces.
pub fn tidy(file: &str) -> (String, String) {
    let file = file.strip_suffix(".AppImage").or(file.strip_suffix(".appimage")).unwrap_or(file);
    let is_version = |w: &str| {
        let w = w.strip_prefix(['v', 'V', 'r']).unwrap_or(w);
        w.starts_with(|c: char| c.is_ascii_digit()) && w.contains('.') && w.chars().all(|c| c.is_ascii_alphanumeric() || ".+~".contains(c))
    };
    let noise = ["linux", "linux64", "linux32", "x86_64", "x86-64", "x64", "x86", "amd64", "i386", "i686", "aarch64", "arm64", "armhf", "64bit", "32bit", "appimage", "glibc", "portable", "release"];
    let spaced = file.replace("x86_64", "x64").replace("x86-64", "x64");
    let (mut name, mut version) = (vec![], String::new());
    for word in spaced.split(['-', '_', ' ']).filter(|w| !w.is_empty()) {
        if !name.is_empty() && version.is_empty() && is_version(word) {
            version = word.trim_start_matches(['v', 'V']).into();
        } else if !name.is_empty() && noise.contains(&word.to_ascii_lowercase().as_str()) || !version.is_empty() {
            // nothing after the version is the name's
        } else {
            name.push(word);
        }
    }
    (if name.is_empty() { file.to_string() } else { name.join(" ") }, version)
}

// ---- AppImages

fn appimage(choice: Choice) -> Result<Game, Problem> {
    let path = choice.path.clone();
    let (name, version) = tidy(&path.file_name().unwrap_or_default().to_string_lossy());
    let mut game = Game { folder: path.parent().unwrap_or(Path::new("/")).into(), choices: vec![choice], whole_folder: false, name, version, engine: "", icon: Icon::None };
    let elf = Elf::read(&path).ok_or_else(|| Problem::new("damaged", format!("{} is damaged", path.display())))?;
    if elf.appimage != 2 {
        return Ok(game); // the first kind of AppImage is a CD image: it says nothing here, but runs
    }
    let squash = match Squash::open(&path, elf.end) {
        Ok(squash) => squash,
        Err(e) if e.kind() == std::io::ErrorKind::Unsupported => return Ok(game),
        Err(e) => return Err(Problem::new("damaged", format!("{}: {e}", path.display()))),
    };
    let damaged = |e: std::io::Error| Problem::new("damaged", format!("{}: {e}", path.display()));
    let names = squash.list(&squash.root().map_err(damaged)?).map_err(damaged)?;
    let file = |name: &str| squash.file(Path::new(name), 8 << 20).ok().flatten();
    let mut icon = String::new();
    if let Some(entry) = names.iter().find(|(n, _)| n.ends_with(".desktop")).and_then(|(n, _)| file(n)) {
        let entry = Desktop::read(&String::from_utf8_lossy(&entry));
        if !entry.name.is_empty() {
            game.name = entry.name;
        }
        if !entry.version.is_empty() {
            game.version = entry.version;
        }
        icon = entry.icon;
    }
    if engine::unity_inside(&squash).is_some() {
        game.engine = "unity";
    }
    let mut pictures = vec![".DirIcon".to_string()];
    if engine::plain(&icon) {
        pictures.splice(0..0, [format!("{icon}.png"), format!("{icon}.svg"), icon.clone(), format!("usr/share/icons/hicolor/256x256/apps/{icon}.png"),
            format!("usr/share/icons/hicolor/128x128/apps/{icon}.png"), format!("usr/share/icons/hicolor/scalable/apps/{icon}.svg")]);
    }
    if let Some(data) = pictures.iter().filter_map(|p| file(p)).find(|d| picture(d).is_some()) {
        game.icon = Icon::Data(data);
    }
    Ok(game)
}

#[derive(Default)]
pub struct Desktop {
    pub name: String,
    pub version: String,
    pub icon: String,
    /// The program's name, without its arguments.
    pub exec: String,
}

impl Desktop {
    pub fn read(text: &str) -> Desktop {
        let mut entry = Desktop::default();
        let mut ours = false;
        for line in text.lines().map(str::trim) {
            if line.starts_with('[') {
                ours = line == "[Desktop Entry]";
                continue;
            }
            let Some((key, value)) = line.split_once('=').filter(|_| ours) else { continue };
            let value = value.trim().replace("\\s", " ");
            match key.trim() {
                "Name" => entry.name = value,
                "X-AppImage-Version" => entry.version = value,
                "Icon" => entry.icon = value,
                "Exec" => entry.exec = value.trim_start_matches('"').split([' ', '"']).next().unwrap_or("").into(),
                _ => {}
            }
        }
        entry
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for (file, name, version) in [("BigRace-1.2-linux-x86_64", "BigRace", "1.2"), ("Maze-2.0.0007.AppImage", "Maze", "2.0.0007"),
            ("Far_Away-v1.2.3-x86_64.AppImage", "Far Away", "1.2.3"), ("arena-2.0.1", "arena", "2.0.1"), ("Some Game 2", "Some Game 2", ""),
            ("1.5", "1.5", ""), ("linux", "linux", ""), ("game_x86_64", "game", "")] {
            assert_eq!(tidy(file), (name.into(), version.into()), "{file}");
        }
    }

    #[test]
    fn desktop_entries() {
        let d = Desktop::read("[Other]\nName=No\n[Desktop Entry]\nName=The Game\nName[de]=Das Spiel\nExec=\"game bin\" %U\nIcon=game\nX-AppImage-Version=2\n[Desktop Action x]\nName=Never");
        assert_eq!((d.name.as_str(), d.icon.as_str(), d.version.as_str()), ("The Game", "game", "2"));
    }
}
