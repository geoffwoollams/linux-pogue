//! Whether a program still reads what the X server sends it. One that hangs doesn't, and so it can be told from one that takes
//! its time over a question, also where it doesn't answer the desktop's own (_NET_WM_PING).
use crate::tree;
use std::collections::HashMap;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_secs(1);
/// So long after the last of it, a program that reads from or writes to a disk counts as at work, as when it saves.
const WORK: Duration = Duration::from_secs(5);
/// What to tell of a socket: its name, the one it is connected to, how much is unread. The numbers of the answers.
const SHOW: [u32; 3] = [1 << NAME, 1 << PEER, 1 << LENGTH];
const NAME: u16 = 0;
const PEER: u16 = 2;
const LENGTH: u16 = 4;

/// Programs that were just asked something, which each finds among what it hasn't read.
pub struct Unread {
    /// Their connections to the X server, and how many bytes waited on each: before they were asked, then the least since.
    programs: Vec<(i32, HashMap<u32, u32>)>,
    next: Instant,
    looked: bool,
    /// What the game has moved to and from disks so far, and when that last changed.
    disk: u64,
    worked: Option<Instant>,
}

impl Unread {
    pub fn before(programs: impl IntoIterator<Item = i32>) -> Unread {
        Unread { programs: programs.into_iter().map(|p| (p, waiting(p))).collect(), next: Instant::now() + EVERY, looked: false, disk: moved(), worked: None }
    }

    fn disk_is_at(&mut self, now: u64) {
        if now != self.disk {
            (self.disk, self.worked) = (now, Some(Instant::now()));
        }
    }

    /// Whether none of them has read anything at any look since, and nothing is at work on a disk. Only connections on which the
    /// question came count.
    pub fn none_read(&mut self) -> bool {
        self.none_read_with(moved)
    }

    fn none_read_with(&mut self, moved: impl FnOnce() -> u64) -> bool {
        if self.next <= Instant::now() {
            self.next = Instant::now() + EVERY;
            for (program, least) in &mut self.programs {
                let now = waiting(*program);
                *least = still(least, &now, !self.looked);
            }
            self.looked = true;
            self.disk_is_at(moved());
        }
        let at_work = self.worked.is_some_and(|w| w.elapsed() < WORK);
        self.looked && !at_work && !self.programs.is_empty() && self.programs.iter().all(|(_, least)| !least.is_empty())
    }
}

/// How much the game's processes have read from and written to disks.
fn moved() -> u64 {
    let about = tree::all().into_iter().filter_map(|p| std::fs::read_to_string(format!("/proc/{p}/io")).ok());
    about.map(|a| a.lines().filter_map(|l| l.strip_prefix("read_bytes: ").or(l.strip_prefix("write_bytes: "))?.parse::<u64>().ok()).sum::<u64>()).sum()
}

/// The connections with more to read than before, the first time; then those with no less.
fn still(before: &HashMap<u32, u32>, now: &HashMap<u32, u32>, first: bool) -> HashMap<u32, u32> {
    let keeps = |socket: &u32, size: u32| if first { size > before.get(socket).copied().unwrap_or(0) } else { before.get(socket).is_some_and(|&b| size >= b) };
    now.iter().filter(|(socket, &size)| keeps(socket, size)).map(|(&socket, &size)| (socket, size)).collect()
}

/// A program's connections to the X server, and how many bytes wait on each to be read.
fn waiting(pid: i32) -> HashMap<u32, u32> {
    let Some(kernel) = Kernel::open() else { return HashMap::new() };
    let files = std::fs::read_dir(format!("/proc/{pid}/fd")).into_iter().flatten().flatten();
    let sockets = files.filter_map(|f| std::fs::read_link(f.path()).ok()?.to_str()?.strip_prefix("socket:[")?.strip_suffix(']')?.parse().ok());
    sockets.filter_map(|socket: u32| {
        let about = kernel.ask(socket)?;
        let number = |kind| about.iter().find(|(k, _)| *k == kind).and_then(|(_, v)| Some(u32::from_ne_bytes(v.get(..4)?.try_into().unwrap())));
        let server = kernel.ask(number(PEER)?)?;
        let is_x = server.iter().any(|(kind, name)| *kind == NAME && name.windows(10).any(|w| w == b".X11-unix/"));
        is_x.then_some((socket, number(LENGTH)?))
    }).collect()
}

/// The kernel's own word on sockets (sock_diag).
struct Kernel(OwnedFd);

impl Kernel {
    fn open() -> Option<Kernel> {
        let fd = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 4) };
        (fd >= 0).then(|| Kernel(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    /// What there is to tell of a unix socket: kinds and values. None if it is another sort, or the kernel can't say.
    fn ask(&self, socket: u32) -> Option<Vec<(u16, Vec<u8>)>> {
        let show = SHOW.iter().sum::<u32>();
        // a header (its size, "by family", a question), then: unix sockets, in any state, this one, whichever it was
        let words = [40, 20 | 1 << 16, 0, 0, 1, u32::MAX, socket, show, u32::MAX, u32::MAX];
        let sent = unsafe { libc::send(self.0.as_raw_fd(), words.as_ptr().cast(), 40, 0) };
        let mut data = [0u8; 1024];
        let size = if sent == 40 { unsafe { libc::recv(self.0.as_raw_fd(), data.as_mut_ptr().cast(), data.len(), libc::MSG_DONTWAIT) } } else { return None };
        let short = |at: usize| u16::from_ne_bytes([data[at], data[at + 1]]);
        if size < 32 || short(4) != 20 {
            return None;
        }
        let (mut at, mut all) = (32, vec![]);
        while at + 4 <= size as usize {
            let end = at + usize::from(short(at)).max(4);
            all.push((short(at + 2), data.get(at + 4..end)?.to_vec()));
            at = end.next_multiple_of(4);
        }
        Some(all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connection() {
        use std::io::{Read, Write};
        use std::os::linux::net::SocketAddrExt;
        use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
        let name = format!("/test/{}/.X11-unix/X9", std::process::id());
        let address = SocketAddr::from_abstract_name(&name).unwrap();
        let server = UnixListener::bind_addr(&address).unwrap();
        let mut client = UnixStream::connect_addr(&address).unwrap();
        let mut served = server.accept().unwrap().0;
        let me = std::process::id() as i32;
        if waiting(me).is_empty() {
            return; // a kernel without this
        }
        let mut asked = Unread::before([me]);
        assert!(!asked.none_read(), "too early to say");
        served.write_all(&[0; 32]).unwrap();
        let look = |asked: &mut Unread| {
            // (other tests' programs move something meanwhile)
            let disk = asked.disk;
            asked.next = Instant::now();
            asked.none_read_with(|| disk)
        };
        assert!(look(&mut asked) && look(&mut asked));
        served.write_all(&[0; 32]).unwrap();
        assert!(look(&mut asked), "more came");
        asked.disk_is_at(asked.disk + 1);
        assert!(!asked.none_read(), "it saves");
        asked.worked = None;
        client.read_exact(&mut [0; 32]).unwrap();
        assert!(!look(&mut asked), "it reads");
        served.write_all(&[0; 64]).unwrap();
        assert!(!look(&mut asked), "it has read once");
        assert!(!look(&mut Unread::before([me])), "what waited before the question");
        assert!(!look(&mut Unread::before([])));
    }
}
