//! The game's processes: everything this program started, and what those started. Ones whose parent has ended become this
//! program's own children (`adopt`), so none is lost.
use std::collections::HashSet;

pub fn adopt() {
    unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) };
}

fn children(pid: i32) -> Vec<i32> {
    let mut all = vec![];
    for task in std::fs::read_dir(format!("/proc/{pid}/task")).into_iter().flatten().flatten() {
        if let Ok(list) = std::fs::read_to_string(task.path().join("children")) {
            all.extend(list.split_whitespace().filter_map(|p| p.parse::<i32>().ok()));
        }
    }
    all
}

/// All of them, without this program.
pub fn all() -> Vec<i32> {
    let mut all = children(std::process::id() as i32);
    let mut seen: HashSet<i32> = all.iter().copied().collect();
    let mut i = 0;
    while i < all.len() {
        for child in children(all[i]) {
            if seen.insert(child) {
                all.push(child);
            }
        }
        i += 1;
    }
    all
}

/// Whether a process is one of them, which its parents tell. Much less to read than all of them, with a game's many threads.
pub fn has(pid: i32) -> bool {
    let me = std::process::id() as i32;
    let mut at = pid;
    for _ in 0..1000 {
        match parent(at) {
            Some(up) if up == me => return true,
            Some(up) if up > 1 => at = up,
            _ => return false,
        }
    }
    false
}

fn parent(pid: i32) -> Option<i32> {
    let about = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // the name before it can have anything in it
    about.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

pub fn signal(signal: i32) {
    for pid in all() {
        unsafe { libc::kill(pid, signal) };
    }
}

/// Whether one of them speaks with another computer, or listens for some: such a game goes on for the others while it
/// stands still here.
pub fn on_a_network() -> bool {
    let mut sockets = HashSet::new();
    let pids = all();
    for pid in &pids {
        for file in std::fs::read_dir(format!("/proc/{pid}/fd")).into_iter().flatten().flatten() {
            if let Some(number) = std::fs::read_link(file.path()).ok().and_then(|l| l.to_str()?.strip_prefix("socket:[")?.strip_suffix(']')?.parse::<u64>().ok()) {
                sockets.insert(number);
            }
        }
    }
    let Some(first) = pids.first().filter(|_| !sockets.is_empty()) else { return false };
    ["tcp", "tcp6", "udp", "udp6"].iter().any(|kind| {
        std::fs::read_to_string(format!("/proc/{first}/net/{kind}")).is_ok_and(|list| list.lines().skip(1).any(|line| busy(line, kind.starts_with("tcp"), &sockets)))
    })
}

/// A line of /proc/net/tcp or udp: one of the sockets, and not just this computer speaking with itself.
fn busy(line: &str, tcp: bool, sockets: &HashSet<u64>) -> bool {
    let f: Vec<&str> = line.split_whitespace().collect();
    let (Some(local), Some(remote), Some(state), Some(number)) = (f.get(1), f.get(2), f.get(3), f.get(9)) else { return false };
    if !number.parse().is_ok_and(|n| sockets.contains(&n)) {
        return false;
    }
    let itself = |a: &str| {
        let host = a.split(':').next().unwrap_or("");
        // 127.x.x.x, written backwards; ::1; the same mapped into IPv6
        host.len() == 8 && host.ends_with("7F") || host == "00000000000000000000000001000000" || host.starts_with("0000000000000000FFFF0000") && host.ends_with("7F")
    };
    // connected or listening; UDP has only "in use"
    (!tcp || matches!(*state, "01" | "0A")) && !itself(local) && !itself(remote)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn family() {
        // a name that looks like more of the list
        let folder = std::env::temp_dir().join(format!("linux-pogue-family-{}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        let odd = folder.join("a) R 1 (b");
        std::os::unix::fs::symlink("/bin/sh", &odd).unwrap();
        let mut child = std::process::Command::new(&odd).args(["-c", "sleep 60 & echo $!; wait"]).stdout(std::process::Stdio::piped()).spawn().unwrap();
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(child.stdout.take().unwrap()), &mut line).unwrap();
        let (first, second) = (child.id() as i32, line.trim().parse::<i32>().unwrap());
        let found = [first, second].map(|p| (has(p), all().contains(&p)));
        unsafe { libc::kill(second, libc::SIGKILL) };
        child.wait().unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(found, [(true, true); 2]);
        for other in [0, 1, -1, std::process::id() as i32, std::os::unix::process::parent_id() as i32, first] {
            assert!(!has(other), "{other}");
        }
    }

    #[test]
    fn network() {
        let sockets = HashSet::from([77]);
        let line = |local: &str, remote: &str, state: &str, n: u32| format!("  0: {local} {remote} {state} 00000000:00000000 00:00000000 00000000  1000        0 {n} 1 0 100");
        assert!(busy(&line("0100A8C0:B000", "08080808:01BB", "01", 77), true, &sockets));
        assert!(!busy(&line("0100A8C0:B000", "08080808:01BB", "01", 78), true, &sockets), "another's");
        assert!(!busy(&line("0100007F:B000", "0100007F:01BB", "01", 77), true, &sockets), "this computer's own");
        assert!(!busy(&line("0100A8C0:B000", "08080808:01BB", "06", 77), true, &sockets), "over");
        assert!(busy(&line("00000000:6D38", "00000000:0000", "07", 77), false, &sockets), "waiting for others");
        assert!(!busy("", true, &sockets));
    }
}
