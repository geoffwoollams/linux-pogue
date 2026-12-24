//! Where a game keeps its saves: only for those whose engine lays it down and where the game's own files say the rest.
use crate::elf::Elf;
use crate::engine::{self, Source};
use crate::info::{self, Desktop, Game, Kind};
use crate::json::Json;
use crate::squash::Squash;
use crate::Problem;
use std::path::{Path, PathBuf};

/// The folders a game is told are its player's.
pub struct Home {
    pub home: PathBuf,
    pub data: PathBuf,
    pub config: PathBuf,
}

pub fn print(path: &Path, home: &Home) -> Result<(), Problem> {
    let game = info::game(path)?;
    let start = game.start();
    let found = match start.kind {
        Kind::AppImage => inside(&start.path, home),
        _ => beside(&game, home),
    };
    let saves = found.into_iter().map(|p| match p.strip_prefix(&home.home) {
        Ok(relative) => relative.into(),
        Err(_) => p.as_path().into(),
    });
    Json::Object(vec![("saves", Json::List(saves.collect())), ("shared", false.into()), ("folder", home.home.as_path().into())]).print();
    Ok(())
}

fn beside(game: &Game, home: &Home) -> Vec<PathBuf> {
    let (start, folder) = (&game.start().path, &game.folder);
    // GOG puts the game itself in game/
    for folder in [folder.to_path_buf(), folder.join("game")] {
        let inside = folder.join("game");
        if folder.join("renpy").is_dir() && inside.is_dir() {
            let all = home.home.join(".renpy");
            let Some(name) = engine::renpy_folder(&inside, &all) else { continue };
            // Ren'Py keeps each save twice where it can, and reads the newer one
            return [all.join(name), inside.join("saves")].into_iter().enumerate().filter(|(i, p)| *i == 0 || p.is_dir()).map(|p| p.1).collect();
        }
        let mut programs: Vec<PathBuf> = std::fs::read_dir(&folder).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
        programs.extend(game.choices.iter().map(|c| c.path.clone()));
        programs.sort_by_key(|p| p != start);
        for program in programs.iter().filter(|p| Elf::read(p).is_some_and(|e| e.program)) {
            if let Some(data) = engine::unity_data(program) {
                return engine::unity(&data).filter(|(c, n)| engine::plain(c) && engine::plain(n)).map(|(c, n)| home.config.join("unity3d").join(c).join(n)).into_iter().collect();
            }
            if let Some(game) = info::godot(program) {
                return game.folder.map(|f| home.data.join(f)).into_iter().collect();
            }
            if let Some(source) = Source::open(program).filter(engine::is_love) {
                return love(&source, home).into_iter().collect();
            }
        }
    }
    vec![]
}

/// One joined to its game: such a game's folder isn't in LOVE's own.
fn love(source: &Source, home: &Home) -> Option<PathBuf> {
    let conf = engine::zipped(source, "conf.lua")?;
    Some(home.data.join(engine::love_identity(&String::from_utf8_lossy(&conf))?))
}

/// The program an AppImage's desktop file names, looked at as one beside its data.
fn inside(path: &Path, home: &Home) -> Vec<PathBuf> {
    let look = || -> Option<PathBuf> {
        let squash = Squash::open(path, Elf::read(path)?.end).ok()?;
        if let Some((company, game)) = engine::unity_inside(&squash) {
            return (engine::plain(&company) && engine::plain(&game)).then(|| home.config.join("unity3d").join(company).join(game));
        }
        let entry = squash.list(&squash.root().ok()?).ok()?.into_iter().find(|(n, _)| n.ends_with(".desktop"))?.0;
        let entry = Desktop::read(&String::from_utf8_lossy(&squash.file(Path::new(&entry), 1 << 20).ok()??));
        let name = Path::new(&entry.exec).file_name()?.to_str()?.to_string();
        for folder in ["usr/bin", "", "bin"] {
            let folder = Path::new(folder);
            for file in [name.clone(), format!("{name}.pck")] {
                let Some(source) = squash.file(&folder.join(file), 600 << 20).ok().flatten().map(Source::Memory) else { continue };
                if let Some(start) = engine::godot_data(&source, None) {
                    return Some(home.data.join(engine::godot(&source, start)?.folder?));
                }
                if engine::is_love(&source) {
                    return love(&source, home);
                }
            }
        }
        None
    };
    look().into_iter().collect()
}
