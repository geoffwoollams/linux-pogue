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
