//! What the head of a program says about it.
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

pub struct Elf {
    /// As `uname -m` calls it.
    pub cpu: &'static str,
    /// Something to start rather than a library: it names its loader, or needs none.
    pub program: bool,
    pub loader: Option<PathBuf>,
    /// Where the program ends, which is where an AppImage's file system or a game's data may begin.
    pub end: u64,
    /// 2 or 1, for an AppImage of that type.
    pub appimage: u8,
    /// A place and a size: the section "pck", where Godot may keep a game.
    pub pck: Option<(u64, u64)>,
}

impl Elf {
    pub fn read(path: &Path) -> Option<Elf> {
        let file = File::open(path).ok()?;
        if !file.metadata().ok()?.is_file() {
            return None;
        }
        Self::of(&file)
    }

    fn of(file: &File) -> Option<Elf> {
        let mut head = [0u8; 64];
        file.read_exact_at(&mut head, 0).ok()?;
        if &head[..4] != b"\x7fELF" || !matches!(head[4], 1 | 2) || !matches!(head[5], 1 | 2) {
            return None;
        }
        let (long, little) = (head[4] == 2, head[5] == 1);
        let number = |b: &[u8], at: usize, size: usize| -> Option<u64> {
            let b = b.get(at..at + size)?;
            Some(if little { b.iter().rev().fold(0, |n, &x| n << 8 | x as u64) } else { b.iter().fold(0, |n, &x| n << 8 | x as u64) })
        };
        let kind = number(&head, 16, 2)?;
        let cpu = match (number(&head, 18, 2)?, long, little) {
            (62, true, _) => "x86_64",
            (3, ..) => "i686",
            (183, ..) => "aarch64",
            (40, ..) => "armv7l",
            (243, true, _) => "riscv64",
            (21, _, true) => "ppc64le",
            (258, true, _) => "loongarch64",
            _ => "other",
        };
        let word = if long { 8 } else { 4 };
        let (phoff, shoff) = (number(&head, if long { 32 } else { 28 }, word)?, number(&head, if long { 40 } else { 32 }, word)?);
        let sizes = if long { 54 } else { 42 };
        let get = |at: usize| number(&head, sizes + at, 2);
        let (phsize, phcount, shsize, shcount, names) = (get(0)?, get(2)?, get(4)?, get(6)?, get(8)?);
        let part = |at: u64, size: u64| -> Option<Vec<u8>> {
            let mut data = vec![0; size.min(1 << 20) as usize];
            file.read_exact_at(&mut data, at).ok()?;
            Some(data)
        };
        let mut loader = None;
        let mut dynamic = false;
        let mut end = shoff.checked_add(shsize * shcount)?;
        for i in 0..phcount {
            let entry = part(phoff.checked_add(i * phsize)?, phsize)?;
            let (at, size) = if long { (number(&entry, 8, 8)?, number(&entry, 32, 8)?) } else { (number(&entry, 4, 4)?, number(&entry, 16, 4)?) };
            match number(&entry, 0, 4)? {
                1 if shoff == 0 => end = end.max(at.checked_add(size)?),
                2 => dynamic = true,
                3 if size <= 4096 => {
                    let mut name = part(at, size)?;
                    name.retain(|&b| b != 0);
                    loader = Some(PathBuf::from(String::from_utf8(name).ok()?));
                }
                _ => {}
            }
        }
        let section = |i: u64| -> Option<(u64, u64, u64)> {
            let s = part(shoff.checked_add(i * shsize)?, shsize)?;
            Some(if long { (number(&s, 0, 4)?, number(&s, 24, 8)?, number(&s, 32, 8)?) } else { (number(&s, 0, 4)?, number(&s, 16, 4)?, number(&s, 20, 4)?) })
        };
        let mut pck = None;
        if let Some((_, at, size)) = section(names).filter(|_| shoff != 0 && shcount < 200) {
            let names = part(at, size).unwrap_or_default();
            pck = (0..shcount).filter_map(section).find(|s| names.get(s.0 as usize..).is_some_and(|n| n.starts_with(b"pck\0"))).map(|s| (s.1, s.2));
        }
        Some(Elf {
            cpu,
            // a program that is loaded anywhere looks like a library but for its loader; one without either is a static one
            program: kind == 2 || kind == 3 && (loader.is_some() || !dynamic || static_pie(&part, phoff, phsize, phcount, &number, long)),
            loader,
            end,
            appimage: if &head[8..10] == b"AI" { head[10] } else { 0 },
            pck,
        })
    }

    /// Whether this computer runs it, as far as its processor and its loader go.
    pub fn runs_here(&self) -> bool {
        let here = std::env::consts::ARCH;
        let suits = self.cpu == here || (here == "x86_64" && self.cpu == "i686") || (here == "aarch64" && self.cpu == "armv7l");
        suits && self.loader.as_ref().is_none_or(|l| l.exists())
    }
}

/// DT_FLAGS_1 says PIE: a program that needs no loader.
fn static_pie(part: &dyn Fn(u64, u64) -> Option<Vec<u8>>, phoff: u64, phsize: u64, count: u64,
    number: &dyn Fn(&[u8], usize, usize) -> Option<u64>, long: bool) -> bool {
    let look = || -> Option<bool> {
        for i in 0..count {
            let entry = part(phoff + i * phsize, phsize)?;
            if number(&entry, 0, 4)? != 2 {
                continue;
            }
            let (at, size) = if long { (number(&entry, 8, 8)?, number(&entry, 32, 8)?) } else { (number(&entry, 4, 4)?, number(&entry, 16, 4)?) };
            let (data, word) = (part(at, size)?, if long { 8 } else { 4 });
            return Some(data.chunks_exact(word * 2).any(|e| number(e, 0, word) == Some(0x6fff_fffb) && number(e, word, word).is_some_and(|v| v & 0x0800_0000 != 0)));
        }
        None
    };
    look().unwrap_or(false)
}
