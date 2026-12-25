//! What a game was made with, where that says something about its name or where its saves are.
use crate::elf::Elf;
use crate::squash::{Node, Squash};
use std::cell::RefCell;
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// How much of a file is read at once.
const PART: u64 = 16 << 10;

/// A file, or one out of an AppImage, of which only the parts that are looked at are read.
pub struct Source<'a> {
    place: Place<'a>,
    size: u64,
    /// The part read last, and where it is: lists are read in small steps.
    kept: RefCell<(u64, Vec<u8>)>,
}

enum Place<'a> {
    File(File),
    Inside(&'a Squash, Node),
    #[cfg(test)]
    Memory(Vec<u8>),
}

impl<'a> Source<'a> {
    fn new(place: Place<'a>, size: u64) -> Source<'a> {
        Source { place, size, kept: (0, vec![]).into() }
    }

    pub fn open(path: &Path) -> Option<Source<'static>> {
        let file = open(path)?;
        let size = file.metadata().ok()?.len();
        Some(Source::new(Place::File(file), size))
    }

    /// None if there is no such file.
    pub fn inside(squash: &'a Squash, path: &Path) -> Option<Source<'a>> {
        let node = squash.find(path).ok()??;
        let size = node.file_size()?;
        Some(Source::new(Place::Inside(squash, node), size))
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn at(&self, mut at: u64, size: usize) -> Option<Vec<u8>> {
        if at.checked_add(size as u64)? > self.size {
            return None;
        }
        let mut data = Vec::with_capacity(size);
        let mut kept = self.kept.borrow_mut();
        while data.len() < size {
            let within = at.checked_sub(kept.0).filter(|&w| w < kept.1.len() as u64);
            let Some(within) = within else {
                *kept = self.part(at)?;
                // it has to have that place, or this would go on for ever
                at.checked_sub(kept.0).filter(|&w| w < kept.1.len() as u64)?;
                continue;
            };
            let part = &kept.1[within as usize..];
            let part = &part[..part.len().min(size - data.len())];
            data.extend_from_slice(part);
            at += part.len() as u64;
        }
        Some(data)
    }

    /// Some of it around a place, and where that begins.
    fn part(&self, at: u64) -> Option<(u64, Vec<u8>)> {
        match &self.place {
            Place::File(file) => {
                let mut data = vec![0; PART.min(self.size - at) as usize];
                file.read_exact_at(&mut data, at).ok()?;
                Some((at, data))
            }
            Place::Inside(squash, node) => squash.part(node, at).ok(),
            #[cfg(test)]
            Place::Memory(data) => Some((0, data.clone())),
        }
    }

    fn number(&self, at: u64, size: usize) -> Option<u64> {
        Some(self.at(at, size)?.iter().rev().fold(0, |n, &b| n << 8 | b as u64))
    }
}

/// A plain file, for reading. Anything else is left alone: a pipe would be waited for without end.
pub fn open(path: &Path) -> Option<File> {
    let file = File::options().read(true).custom_flags(libc::O_NONBLOCK).open(path).ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

/// All of a file that isn't larger than `most`.
pub fn whole(path: &Path, most: u64) -> Option<Vec<u8>> {
    let mut data = vec![];
    open(path)?.take(most + 1).read_to_end(&mut data).ok()?;
    (data.len() as u64 <= most).then_some(data)
}

/// A small text file.
pub fn text(path: &Path) -> Option<String> {
    let mut data = vec![];
    open(path)?.take(1 << 20).read_to_end(&mut data).ok()?;
    Some(String::from_utf8_lossy(&data).into_owned())
}

// ---- Godot

#[derive(Default, Debug, PartialEq)]
pub struct Godot {
    pub name: String,
    pub version: String,
    /// Its folder under XDG_DATA_HOME; None if that isn't certain.
    pub folder: Option<String>,
}

/// Where in a file a Godot game's data begins, if it has some.
pub fn godot_data(source: &Source, elf: Option<&Elf>) -> Option<u64> {
    let magic = |at: u64| source.at(at, 4).is_some_and(|m| m == b"GDPC");
    if magic(0) {
        return Some(0);
    }
    if let Some((at, _)) = elf.and_then(|e| e.pck).filter(|p| magic(p.0)) {
        return Some(at);
    }
    let size = source.size();
    let last = size.checked_sub(12)?;
    if !magic(last + 8) {
        return None;
    }
    last.checked_sub(source.number(last, 8)?).filter(|&at| magic(at))
}

pub fn godot(source: &Source, start: u64) -> Option<Godot> {
    let n = |at: u64, size: usize| source.number(start.checked_add(at)?, size);
    let format = n(4, 4)?;
    // where the list of files is, and what their places count from
    let (mut at, base) = match format {
        0 | 1 => (84, 0),
        2 | 3 => {
            let flags = n(20, 4)?;
            if flags & 1 != 0 {
                return None; // its list is encrypted
            }
            let from = if flags & 2 != 0 || format == 3 { start } else { 0 };
            let files = n(24, 8)?;
            // from format 3 on the list is somewhere else in the file
            (if format == 3 { n(32, 8)? } else { 32 + 64 }, from.checked_add(files)?)
        }
        _ => return None,
    };
    let count = n(at, 4)?;
    at += 4;
    for _ in 0..count.min(200_000) {
        let length = n(at, 4)?;
        if length > 4096 {
            return None;
        }
        let name = source.at(start + at + 4, length as usize)?;
        at += 4 + length;
        let (place, size) = (n(at, 8)?, n(at + 8, 8)?);
        let flags = if format >= 2 { n(at + 32, 4)? } else { 0 };
        at += if format >= 2 { 36 } else { 32 };
        let name = String::from_utf8_lossy(&name);
        if name.trim_end_matches('\0').trim_start_matches("res://") == "project.binary" {
            if flags & 1 != 0 || size > 16 << 20 {
                return None;
            }
            return godot_project(&source.at(base.checked_add(place)?, size as usize)?);
        }
    }
    None
}

/// project.binary: names, and values of which only texts and yes or no are looked at.
fn godot_project(data: &[u8]) -> Option<Godot> {
    let n = |at: usize| Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?) as usize);
    if data.get(..4)? != b"ECFG" {
        return None;
    }
    let (mut game, mut own, mut folder) = (Godot::default(), false, String::new());
    let mut at = 8;
    for _ in 0..n(4)? {
        let length = n(at)?;
        let key = String::from_utf8_lossy(data.get(at + 4..at.checked_add(4 + length)?)?).into_owned();
        at += 4 + length;
        let size = n(at)?;
        let value = data.get(at + 4..at.checked_add(4 + size)?)?;
        at += 4 + size;
        let kind = value.get(..4).map(|k| k[0]);
        let text = || {
            let length = u32::from_le_bytes(value.get(4..8)?.try_into().ok()?) as usize;
            Some(String::from_utf8_lossy(value.get(8..8usize.checked_add(length)?)?).into_owned())
        };
        let text = if kind == Some(4) { text() } else { None };
        match key.as_str() {
            "application/config/name" => game.name = text.unwrap_or_default(),
            "application/config/version" => game.version = text.unwrap_or_default(),
            "application/config/custom_user_dir_name" => folder = text.unwrap_or_default(),
            "application/config/use_custom_user_dir" => own = value.get(4).is_some_and(|&v| v != 0) && kind == Some(1),
            _ => {}
        }
    }
    game.folder = godot_folder(&game.name, own, &folder);
    Some(game)
}

fn godot_folder(name: &str, own: bool, folder: &str) -> Option<String> {
    let safe = |name: &str, slashes: bool| -> Option<String> {
        // as OS::get_safe_dir_name does it, which differs in small things between versions: anything odd isn't certain
        let odd = |c: char| c.is_control() || ":*?\"<>|\\".contains(c) || (c == '/' && !slashes);
        let name = name.trim();
        (!name.is_empty() && !name.contains(odd) && !name.starts_with(['/', '.']) && !name.contains("..") && !name.ends_with(['.', '/'])).then(|| name.to_string())
    };
    if own {
        // without a name of its own, the game's
        return safe(if folder.is_empty() { name } else { folder }, true);
    }
    Some(format!("godot/app_userdata/{}", safe(name, false)?))
}

// ---- LOVE

/// A file out of a zip archive, which may have a program ahead of it.
pub fn zipped(source: &Source, wanted: &str) -> Option<Vec<u8>> {
    let size = source.size();
    let tail = size.min(66_000) as usize;
    let end = source.at(size - tail as u64, tail)?;
    let at = end.windows(4).rposition(|w| w == b"PK\x05\x06")?;
    let field = |at: usize, size: usize| Some(end.get(at..at + size)?.iter().rev().fold(0u64, |n, &b| n << 8 | b as u64));
    let (count, length, listed) = (field(at + 10, 2)?, field(at + 12, 4)?, field(at + 16, 4)?);
    let list = (size - tail as u64 + at as u64).checked_sub(length)?;
    // places count from where the archive begins, which isn't always written into it
    let shift = list.checked_sub(listed)?;
    if length > 64 << 20 {
        return None;
    }
    let data = source.at(list, length as usize)?;
    let n = |at: usize, size: usize| Some(data.get(at..at + size)?.iter().rev().fold(0u64, |n, &b| n << 8 | b as u64));
    let mut at = 0;
    for _ in 0..count {
        if data.get(at..at + 4)? != b"PK\x01\x02" {
            return None;
        }
        let (how, packed, size) = (n(at + 10, 2)?, n(at + 20, 4)?, n(at + 24, 4)?);
        let (name, extra, note, place) = (n(at + 28, 2)? as usize, n(at + 30, 2)? as usize, n(at + 32, 2)? as usize, n(at + 42, 4)?);
        if data.get(at + 46..at + 46 + name)? == wanted.as_bytes() {
            if size > 1 << 20 || packed > 1 << 20 {
                return None;
            }
            let start = shift.checked_add(place)?;
            let ahead = 30 + source.number(start + 26, 2)? + source.number(start + 28, 2)?;
            let body = source.at(start + ahead, packed as usize)?;
            if how == 0 {
                return Some(body);
            }
            let mut out = vec![];
            flate2::read::DeflateDecoder::new(&body[..]).take(1 << 20).read_to_end(&mut out).ok()?;
            return (how == 8).then_some(out);
        }
        at += 46 + name + extra + note;
    }
    None
}

pub fn is_love(source: &Source) -> bool {
    zipped(source, "main.lua").is_some()
}

/// The folder a LOVE game names for its saves, if conf.lua gives it in plain words and once.
pub fn love_identity(conf: &str) -> Option<String> {
    let mut found = None;
    for line in conf.lines() {
        let line = line.split("--").next().unwrap_or("").trim();
        let Some((name, value)) = line.split_once('=') else { continue };
        if !name.trim().ends_with(".identity") {
            continue;
        }
        let value = quoted(value.trim().trim_end_matches([';', ',']))?;
        if found.replace(value).is_some() {
            return None;
        }
    }
    found.filter(|f| plain(f))
}

/// The text within the quotes, if there is nothing else.
fn quoted(value: &str) -> Option<String> {
    let value = value.trim();
    let mark = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let inner = value.strip_prefix(mark)?.strip_suffix(mark)?;
    (!inner.contains([mark, '\\'])).then(|| inner.to_string())
}

/// One name of a folder, and nothing that leads elsewhere.
pub fn plain(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && name.len() < 256 && !name.contains(['/', '\0', '\n'])
}

// ---- Ren'Py

/// What options.rpy says a setting is, if it is a plain text.
pub fn renpy_option(game: &Path, name: &str) -> Option<String> {
    for line in text(&game.join("options.rpy"))?.lines() {
        let line = line.trim();
        let line = line.strip_prefix("define ").or(line.strip_prefix("default ")).unwrap_or(line);
        if let Some(value) = line.strip_prefix(name).and_then(|l| l.trim_start().strip_prefix('=')) {
            let value = value.trim();
            let value = value.strip_prefix("_(").and_then(|v| v.strip_suffix(')')).unwrap_or(value);
            return quoted(value);
        }
    }
    None
}

/// The folder a game's saves are in, by the name of it in `saves`. A compiled script has it among its other texts, so there
/// it is the one that such a folder has as its name, or that looks like one.
pub fn renpy_folder(game: &Path, saves: &Path) -> Option<String> {
    if game.join("options.rpy").exists() {
        return renpy_option(game, "config.save_directory").filter(|f| plain(f));
    }
    let data = whole(&game.join("options.rpyc"), 16 << 20)?;
    let mut found = renpy_texts(&data)?;
    found.retain(|f| plain(f));
    found.dedup();
    // before the game was ever started: Ren'Py makes the name for each new game, with the time in seconds at its end
    let new = |f: &&String| f.rsplit_once('-').is_some_and(|(n, t)| !n.is_empty() && t.len() == 10 && t.bytes().all(|b| b.is_ascii_digit()));
    let there: Vec<&String> = found.iter().filter(|f| saves.join(f).is_dir()).collect();
    let made: Vec<&String> = found.iter().filter(new).collect();
    match (&there[..], &made[..]) {
        ([one], _) | ([], [one]) => Some(one.to_string()),
        _ => None,
    }
}

/// The texts in quotes in a compiled script, which is a pickled tree, packed.
fn renpy_texts(data: &[u8]) -> Option<Vec<String>> {
    let rest = data.strip_prefix(b"RENPY RPC2")?;
    let mut tree = None;
    for slot in rest.chunks_exact(12) {
        let n = |at: usize| u32::from_le_bytes(slot[at..at + 4].try_into().unwrap()) as usize;
        match n(0) {
            0 => break,
            1 => tree = data.get(n(4)..n(4).checked_add(n(8))?),
            _ => {}
        }
    }
    let mut out = vec![];
    flate2::read::ZlibDecoder::new(tree?).take(64 << 20).read_to_end(&mut out).ok()?;
    // a short text there: 0x8c, its length, itself
    let mut all: Vec<String> = out.windows(2).enumerate().filter(|(_, w)| w[0] == 0x8c)
        .filter_map(|(i, w)| quoted(std::str::from_utf8(out.get(i + 2..i + 2 + w[1] as usize)?).ok()?)).collect();
    all.sort();
    Some(all)
}

// ---- Unity

/// The company and the game's name, which are also its folders.
pub fn unity(data: &Path) -> Option<(String, String)> {
    unity_names(&text(&data.join("app.info"))?)
}

/// The same for a game in an AppImage.
pub fn unity_inside(squash: &Squash) -> Option<(String, String)> {
    ["usr/bin", "", "bin", "usr"].iter().find_map(|folder| {
        let folder = Path::new(folder);
        let data = squash.list(&squash.find(folder).ok()??).ok()?.into_iter().find(|(name, _)| name.ends_with("_Data"))?.0;
        unity_names(&String::from_utf8_lossy(&squash.file(&folder.join(data).join("app.info"), 4096).ok()??))
    })
}

fn unity_names(about: &str) -> Option<(String, String)> {
    let mut lines = about.lines().map(|l| l.trim_end_matches('\r').to_string());
    Some((lines.next()?, lines.next().filter(|n| !n.is_empty())?))
}

/// NAME_Data beside a program NAME, NAME.x86_64 or NAME.x86.
pub fn unity_data(program: &Path) -> Option<PathBuf> {
    let name = program.file_name()?.to_str()?;
    let stem = [".x86_64", ".x86"].iter().find_map(|e| name.strip_suffix(e)).unwrap_or(name);
    Some(program.with_file_name(format!("{stem}_Data"))).filter(|d| d.is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identities() {
        assert_eq!(love_identity("function love.conf(t)\n t.identity = \"ducks\" -- its folder\nend"), Some("ducks".into()));
        assert_eq!(love_identity("-- t.identity = \"no\"\nt.window.title = 'x'"), None);
        for odd in ["t.identity = name", "t.identity = nil", "t.identity = \"a\" .. b", "t.identity = \"../x\"", "t.identity = 'a'\nt.identity = 'b'"] {
            assert_eq!(love_identity(odd), None, "{odd}");
        }
    }

    #[test]
    fn godot_folders() {
        assert_eq!(godot_folder("My Game", false, "").as_deref(), Some("godot/app_userdata/My Game"));
        assert_eq!(godot_folder("My Game", true, "Studio/Game").as_deref(), Some("Studio/Game"));
        assert_eq!(godot_folder("My Game", true, "").as_deref(), Some("My Game"));
        for (name, own, folder) in [("What?", false, ""), ("", false, ""), ("G", true, "../up"), ("G", true, "/etc")] {
            assert_eq!(godot_folder(name, own, folder), None);
        }
    }

    #[test]
    fn parts_of_a_file() {
        let path = std::env::temp_dir().join(format!("linux-pogue-parts-{}", std::process::id()));
        let all: Vec<u8> = (0..PART as u32 * 3 + 77).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &all).unwrap();
        let source = Source::open(&path).unwrap();
        for (at, size) in [(0, 4), (3, 9), (PART as usize - 2, 5), (PART as usize - 1, PART as usize * 2 + 9), (1, 1), (all.len() - 3, 3), (0, all.len()), (all.len(), 0)] {
            assert_eq!(source.at(at as u64, size).as_deref(), Some(&all[at..at + size]), "{at} {size}");
        }
        assert!(source.at(all.len() as u64 - 3, 4).is_none() && source.at(u64::MAX, 2).is_none());
        // it became shorter meanwhile
        File::options().write(true).open(&path).unwrap().set_len(10).unwrap();
        assert!(source.at(PART * 2, 4).is_none());
        assert!(whole(&path, 9).is_none() && whole(&path, 10).is_some_and(|d| d == all[..10]));
        std::fs::remove_file(&path).unwrap();
        let name = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(whole(&path, 9).is_none() && text(&path).is_none() && Source::open(&path).is_none(), "a pipe isn't waited for");
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn damaged_data_is_no_game() {
        for data in [&b"GDPC"[..], b"GDPC\x02\0\0\0", b"PK\x05\x06", b"", b"GDPC\x03\0\0\0\x04\0\0\0\0\0\0\0\0\0\0\0\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff"] {
            let source = Source::new(Place::Memory(data.to_vec()), data.len() as u64);
            assert!(godot(&source, 0).is_none() && !is_love(&source));
        }
        assert!(godot_project(b"ECFG\xff\xff\xff\xff\xff\xff\xff\xff").is_none());
        assert!(renpy_texts(b"RENPY RPC2\x01\0\0\0\xff\xff\xff\xff\xff\xff\xff\xff").is_none());
    }
}
