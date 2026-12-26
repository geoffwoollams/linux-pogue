//! Controllers, read as the kernel gives them (evdev), so that the menu can be opened and used with them. While it is
//! open they are kept from the game: the kernel gives their events to this program alone (EVIOCGRAB).
use crate::json::Json;
use pogue_overlay::menu::PadStyle;
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const KEYS: usize = 0x300;
const FOLDER: &str = "/dev/input";
/// How far a stick may be from its middle and still count as let go.
const STILL: i32 = 9000;

const fn ask(number: u64, size: usize) -> u64 {
    2 << 30 | (size as u64) << 16 | (b'E' as u64) << 8 | number
}

fn get(file: &File, number: u64, data: &mut [u8]) -> bool {
    unsafe { libc::ioctl(file.as_raw_fd(), ask(number, data.len()) as _, data.as_mut_ptr()) >= 0 }
}

fn bit(bits: &[u8], n: usize) -> bool {
    bits.get(n / 8).is_some_and(|b| b & 1 << (n % 8) != 0)
}

/// The overlay's buttons, by the kernel's names for where they are.
const BUTTONS: [(u16, u32); 11] = [
    (0x130, 0), (0x131, 1), (0x133, 2), (0x134, 3), (0x13a, 4), (0x13c, 5), (0x13b, 6), // south, east, two more, select, mode, start
    (0x220, 11), (0x221, 12), (0x222, 13), (0x223, 14), // directions
];

#[derive(Clone, Copy, Default)]
struct Axis {
    least: i32,
    most: i32,
    value: i32,
}

impl Axis {
    fn of(file: &File, number: u64) -> Option<Axis> {
        let mut data = [0u8; 24];
        let n = |d: &[u8], i: usize| i32::from_ne_bytes(d[i * 4..i * 4 + 4].try_into().unwrap());
        (get(file, 0x40 + number, &mut data) && n(&data, 2) > n(&data, 1)).then(|| Axis { value: n(&data, 0), least: n(&data, 1), most: n(&data, 2) })
    }

    /// -32768 to 32767.
    fn even(&self) -> i32 {
        let (least, most) = (self.least as i64, self.most as i64);
        ((self.value as i64 - least).clamp(0, most - least) * 65535 / (most - least) - 32768) as i32
    }
}

pub struct Pad {
    file: File,
    path: PathBuf,
    /// The number the overlay knows it by.
    pub number: u32,
    pub guid: String,
    pub name: String,
    /// How its buttons are drawn.
    pub style: PadStyle,
    vendor: u16,
    product: u16,
    keys: [u8; KEYS / 8],
    sticks: [Option<Axis>; 4],
    hat: (i32, i32),
    /// Only this program gets its events.
    ours: bool,
    /// Something came from it.
    used: bool,
    /// The kernel keeps its sticks' movements back, and whether it can.
    quiet: bool,
    can_be_quiet: bool,
}

impl Pad {
    fn open(path: &Path) -> Option<Pad> {
        let file = File::options().read(true).custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC).open(path).ok()?;
        let mut has = [0u8; KEYS / 8];
        if !get(&file, 0x21, &mut has) || !bit(&has, 0x130) {
            return None;
        }
        let mut id = [0u8; 8];
        get(&file, 0x02, &mut id);
        let mut name = [0u8; 256];
        get(&file, 0x06, &mut name);
        let name: Vec<u8> = name.into_iter().take_while(|&b| b != 0).collect();
        let name_text = String::from_utf8_lossy(&name).into_owned();
        let n = |i: usize| u16::from_ne_bytes([id[i * 2], id[i * 2 + 1]]);
        let mut pad = Pad {
            guid: guid(n(0), &name, n(1), n(2), n(3)), style: style(&name_text), name: name_text, vendor: n(1), product: n(2),
            path: path.into(), number: 0, keys: [0; KEYS / 8], sticks: [None; 4], hat: (0, 0), ours: false, used: false, quiet: false, can_be_quiet: true, file,
        };
        pad.look();
        Some(pad)
    }

    /// What is held now.
    fn look(&mut self) {
        get(&self.file, 0x18, &mut self.keys);
        self.look_at_sticks();
        let hat = |n| Axis::of(&self.file, n).map_or(0, |a| a.value.signum());
        self.hat = (hat(0x10), hat(0x11));
    }

    fn look_at_sticks(&mut self) {
        for (stick, number) in self.sticks.iter_mut().zip([0, 1, 3, 4]) {
            *stick = Axis::of(&self.file, number);
        }
    }

    /// Without its sticks and triggers it wakes this program only when a button is pressed, not hundreds of times a second.
    fn set_quiet(&mut self, quiet: bool) {
        #[repr(C)]
        struct Mask {
            kind: u32,
            size: u32,
            codes: u64,
        }
        // one bit for each axis: all of them, or only the two of a direction pad
        let codes: u64 = if quiet { 3 << 0x10 } else { !0 };
        let mask = Mask { kind: 3, size: 8, codes: &raw const codes as u64 };
        if unsafe { libc::ioctl(self.file.as_raw_fd(), 0x4010_4593, &raw const mask) } == 0 {
            self.quiet = quiet;
        } else {
            self.can_be_quiet = false; // before Linux 4.4
        }
    }

    /// Returns whether it is still there, and whether anything changed.
    fn read(&mut self) -> (bool, bool) {
        const SIZE: usize = std::mem::size_of::<libc::input_event>();
        let (mut data, mut changed) = ([0u8; SIZE * 64], false);
        let there = loop {
            let size = match self.file.read(&mut data) {
                Ok(0) => break false,
                Ok(size) => size,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => break e.kind() == std::io::ErrorKind::WouldBlock,
            };
            for event in data[..size].chunks_exact(SIZE) {
                let event = &event[SIZE - 8..];
                let (kind, code) = (u16::from_ne_bytes([event[0], event[1]]), u16::from_ne_bytes([event[2], event[3]]));
                let value = i32::from_ne_bytes(event[4..8].try_into().unwrap());
                changed = true;
                match (kind, code) {
                    (1, code) if (code as usize) < KEYS => {
                        let (byte, bit) = (code as usize / 8, 1 << (code % 8));
                        if value != 0 { self.keys[byte] |= bit } else { self.keys[byte] &= !bit }
                    }
                    (3, 0x10) => self.hat.0 = value.signum(),
                    (3, 0x11) => self.hat.1 = value.signum(),
                    (3, code) => {
                        if let Some(stick) = [0, 1, 3, 4].iter().position(|&c| c == code).and_then(|i| self.sticks[i].as_mut()) {
                            stick.value = value;
                        }
                    }
                    (0, 3) => self.look(), // some were lost
                    _ => {}
                }
            }
        };
        if changed && self.quiet {
            self.look_at_sticks();
        }
        self.used |= changed;
        (there, changed)
    }

    pub fn state(&self) -> (u32, i32, i32) {
        let mut buttons = BUTTONS.iter().filter(|(key, _)| bit(&self.keys, *key as usize)).fold(0, |all, (_, to)| all | 1 << to);
        for (held, to) in [(self.hat.1 < 0, 11), (self.hat.1 > 0, 12), (self.hat.0 < 0, 13), (self.hat.0 > 0, 14)] {
            buttons |= u32::from(held) << to;
        }
        let stick = |i: usize| self.sticks[i].map_or(0, |a| a.even());
        (buttons, stick(0), stick(1))
    }

    fn let_go(&self) -> bool {
        let still = |a: &Axis| a.even().abs() < STILL;
        self.hat == (0, 0) && self.keys[0x120 / 8..].iter().all(|&b| b == 0) && self.sticks.iter().flatten().all(still)
    }

    fn set_ours(&mut self, ours: bool) {
        if self.ours != ours {
            let done = unsafe { libc::ioctl(self.file.as_raw_fd(), 0x4004_4590, libc::c_int::from(ours)) } == 0;
            self.ours = ours && done;
        }
    }

    fn is_steams(&self) -> bool {
        (self.vendor, self.product) == (0x28de, 0x11ff)
    }
}

fn style(name: &str) -> PadStyle {
    let name = name.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| name.contains(w));
    if has(&["nintendo", "joy-con", "pro controller"]) {
        PadStyle::Nintendo
    } else if has(&["sony", "playstation", "dualsense", "dualshock"]) {
        PadStyle::PlayStation
    } else {
        PadStyle::Xbox
    }
}

/// As SDL makes it for a device of the kernel's.
fn guid(bus: u16, name: &[u8], vendor: u16, product: u16, version: u16) -> String {
    let mut crc = 0u16;
    for &byte in name {
        let (mut part, mut r) = (0u16, crc as u8 ^ byte);
        for _ in 0..8 {
            part = (if (part as u8 ^ r) & 1 != 0 { 0xa001 } else { 0 }) ^ part >> 1;
            r >>= 1;
        }
        crc = part ^ crc >> 8;
    }
    [bus, crc, vendor, 0, product, 0, version, 0].iter().flat_map(|n| n.to_le_bytes()).map(|b| format!("{b:02x}")).collect()
}

/// Which controllers the menu listens to.
#[derive(Default, Clone)]
pub struct Players {
    /// What --player named: controllers' ids, or "keyboard".
    pub named: Vec<String>,
    pub only: bool,
}

impl Players {
    fn has(&self, id: &str) -> bool {
        // the model is enough: what else is in an id differs between the ways a controller is read
        let model = |id: &str| Some((id.get(8..12)?.to_ascii_lowercase(), id.get(16..20)?.to_ascii_lowercase(), id.split_once('#').map_or("1", |p| p.1).to_string()));
        !self.only || self.named.iter().any(|n| n == id || model(n).is_some_and(|m| Some(m) == model(id)))
    }

    pub fn keyboard(&self) -> bool {
        !self.only || self.named.iter().any(|n| n == "keyboard")
    }
}

pub struct Pads {
    pub all: Vec<Pad>,
    watch: Option<File>,
    count: u32,
    players: Players,
    /// When to look at the folder again: a device that is new can be opened only a moment later.
    again: Option<Instant>,
}

impl Pads {
    pub fn new(players: Players) -> Pads {
        let watch = unsafe {
            let fd = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
            (fd >= 0).then(|| File::from(OwnedFd::from_raw_fd(fd)))
        };
        if let Some(watch) = &watch {
            let folder = std::ffi::CString::new(FOLDER).unwrap();
            unsafe { libc::inotify_add_watch(watch.as_raw_fd(), folder.as_ptr(), libc::IN_CREATE | libc::IN_ATTRIB) };
        }
        let mut pads = Pads { all: vec![], watch, count: 0, players, again: None };
        pads.search();
        pads
    }

    fn search(&mut self) {
        let mut paths: Vec<PathBuf> = std::fs::read_dir(FOLDER).into_iter().flatten().flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("event")).map(|e| e.path()).collect();
        paths.retain(|p| !self.all.iter().any(|a| a.path == *p));
        paths.sort_by_key(|p| (p.as_os_str().len(), p.clone()));
        for path in paths {
            if let Some(mut pad) = Pad::open(&path) {
                self.count += 1;
                pad.number = self.count;
                self.all.push(pad);
            }
        }
    }

    pub fn files(&self) -> Vec<RawFd> {
        self.all.iter().map(|p| p.file.as_raw_fd()).chain(self.watch.as_ref().map(|w| w.as_raw_fd())).collect()
    }

    /// Reads what there is: the numbers of controllers that changed, and of those that went.
    pub fn read(&mut self) -> (Vec<u32>, Vec<u32>) {
        let mut names = [0u8; 4096];
        while self.watch.as_mut().is_some_and(|w| w.read(&mut names).is_ok_and(|n| n > 0)) {
            self.again = Some(Instant::now() + Duration::from_millis(200));
        }
        let (mut changed, mut gone) = (vec![], vec![]);
        if self.again.take_if(|t| *t <= Instant::now()).is_some() {
            let before = self.count;
            self.search();
            changed.extend(before + 1..=self.count);
        }
        self.all.retain_mut(|pad| {
            let (there, news) = pad.read();
            if !there {
                gone.push(pad.number);
            } else if news {
                changed.push(pad.number);
            }
            there
        });
        (changed, gone)
    }

    pub fn next(&self) -> Option<Instant> {
        self.again
    }

    /// Whether the menu listens to this one. Steam gives a controller it handles a second time, as one of its own.
    pub fn counts(&self, number: u32) -> bool {
        let Some(at) = self.all.iter().position(|p| p.number == number) else { return false };
        let steams = self.all.iter().any(Pad::is_steams);
        (!steams || self.all[at].is_steams()) && (!self.players.only || self.players.has(&self.ids()[at]))
    }

    fn ids(&self) -> Vec<String> {
        self.all.iter().enumerate().map(|(i, pad)| {
            let same = self.all[..i].iter().filter(|p| p.guid == pad.guid).count();
            if same == 0 { pad.guid.clone() } else { format!("{}#{}", pad.guid, same + 1) }
        }).collect()
    }

    /// Whether the menu is open, and so listens to sticks. Returns those that weren't listened to until now.
    pub fn listen(&mut self, open: bool) -> Vec<u32> {
        let mut heard = vec![];
        for pad in &mut self.all {
            // one that gives no sign isn't somebody's yet: its first is waited for, whatever it is
            let quiet = !open && !pad.ours && pad.used && pad.can_be_quiet;
            if pad.quiet != quiet {
                pad.set_quiet(quiet);
                if !quiet {
                    pad.look();
                    heard.push(pad.number);
                }
            }
        }
        heard
    }

    /// Keep them from the game, or give them back. Either happens only once nothing is held on one, or the game would take
    /// a button for held until it is pressed again. Returns whether some are still to change.
    pub fn keep(&mut self, ours: bool) -> bool {
        let numbers: Vec<bool> = self.all.iter().map(|p| !self.players.only || self.counts(p.number)).collect();
        let mut waiting = false;
        for (pad, counts) in self.all.iter_mut().zip(numbers) {
            let ours = ours && counts;
            if pad.ours != ours {
                if pad.quiet {
                    pad.look_at_sticks(); // nothing has told of them
                }
                if pad.let_go() { pad.set_ours(ours) } else { waiting = true }
            }
        }
        waiting
    }

    /// All of them at once, whatever is held: nobody will look at them again.
    pub fn give_back(&mut self) {
        self.all.iter_mut().for_each(|pad| pad.set_ours(false));
    }
}

pub fn print() {
    let pads = Pads::new(Players::default());
    let all = pads.ids().into_iter().zip(&pads.all).map(|(id, pad)| Json::Object(vec![("id", id.into()), ("name", pad.name.as_str().into())]));
    Json::List(all.collect()).print();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        // what SDL 3 says for a wired Xbox 360 controller
        let id = guid(3, b"Microsoft X-Box 360 pad", 0x45e, 0x28e, 0x110);
        assert_eq!((&id[..4], &id[8..]), ("0300", "5e0400008e02000010010000"));
        let players = |named: &[&str], only| Players { named: named.iter().map(|n| n.to_string()).collect(), only };
        assert!(players(&[], false).has(&id) && players(&[], false).keyboard());
        assert!(!players(&[], true).has(&id) && !players(&["x"], true).keyboard());
        assert!(players(&["030000005e0400008e02000099996800"], true).has(&id), "read another way");
        assert!(!players(&["030000005e0400008e02000010010000#2"], true).has(&id));
        assert!(players(&["keyboard"], true).keyboard());
    }

    #[test]
    fn styles() {
        for (name, is) in [("Nintendo Switch Pro Controller", PadStyle::Nintendo), ("Sony Interactive Entertainment DualSense", PadStyle::PlayStation), ("Microsoft X-Box 360 pad", PadStyle::Xbox)] {
            assert_eq!(style(name), is, "{name}");
        }
    }

    #[test]
    fn axes() {
        let at = |value| Axis { least: 0, most: 255, value }.even();
        assert_eq!((at(0), at(255)), (-32768, 32767));
        assert!(at(128).abs() < 300);
        assert_eq!(Axis { least: -1, most: 1, value: 9 }.even(), 32767);
    }
}
