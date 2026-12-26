//! AppImages: they mount themselves with FUSE. Where that doesn't work they are unpacked to a folder of ours, once.
use crate::elf::Elf;
use crate::run::log;
use crate::squash::Squash;
use crate::Problem;
use std::ffi::OsString;
use std::fs::File;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};

/// Whether it can mount itself here.
pub fn mounts(path: &Path, elf: &Elf) -> bool {
    let device = std::fs::File::options().read(true).write(true).open("/dev/fuse").is_ok();
    let helper = std::env::var_os("PATH").is_some_and(|all| std::env::split_paths(&all).any(|f| ["fusermount3", "fusermount"].iter().any(|n| f.join(n).is_file())));
    device && helper && (!needs_library(path, elf) || has_library())
}

/// Older ones use the desktop's libfuse 2, which newer systems don't have any more.
fn needs_library(path: &Path, elf: &Elf) -> bool {
    let mut head = vec![0; elf.end.min(4 << 20) as usize];
    let read = std::fs::File::open(path).and_then(|f| f.read_exact_at(&mut head, 0));
    read.is_ok() && head.windows(12).any(|w| w == b"libfuse.so.2")
}

fn has_library() -> bool {
    unsafe {
        let library = libc::dlopen(c"libfuse.so.2".as_ptr(), libc::RTLD_LAZY);
        !library.is_null() && libc::dlclose(library) == 0
    }
}

/// An AppImage unpacked, which nobody removes while this is kept.
pub struct Unpacked {
    pub folder: PathBuf,
    _kept: Option<File>,
}

impl Unpacked {
    /// None if it isn't there, or being removed.
    fn take(folder: &Path) -> Option<Unpacked> {
        let kept = File::open(folder).ok()?;
        let kept = kept.lock_shared().ok().map(|_| kept);
        folder.is_dir().then(|| Unpacked { folder: folder.into(), _kept: kept })
    }
}

/// What the names of all that is an AppImage's begin with.
fn mark(path: &Path) -> String {
    let place = path.to_string_lossy().bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
    format!("{place:016x}")
}

/// What it was unpacked to: made now, or as it was left.
pub fn unpacked(path: &Path, elf: &Elf, cache: &Path) -> Result<Unpacked, Problem> {
    let failed = |e: std::io::Error| Problem::new(if e.kind() == std::io::ErrorKind::InvalidData { "damaged" } else { "cannot-unpack" }, format!("{}: {e}", path.display()));
    let about = std::fs::metadata(path).map_err(failed)?;
    if elf.appimage != 2 {
        return Err(Problem::new("cannot-unpack", format!("{} is of an old kind that only runs with FUSE", path.display())));
    }
    let mark = mark(path);
    let folder = cache.join(format!("{mark}-{:x}-{:x}", about.len(), about.mtime()));
    // whose it is and the disk that is on, for `tidy`
    let from = cache.join(format!("{mark}.from"));
    let whose = [path.as_os_str().as_bytes(), b"\0", about.dev().to_string().as_bytes()].concat();
    let write_from = || if std::fs::read(&from).is_ok_and(|f| f == whose) { Ok(()) } else { std::fs::write(&from, &whose) };
    if let Some(there) = Unpacked::take(&folder) {
        let _ = write_from();
        return Ok(there);
    }
    std::fs::create_dir_all(cache).map_err(failed)?;
    // one at a time, whichever they are: a second start of the same one then finds it unpacked
    let turn = File::open(cache).map_err(failed)?;
    let _ = turn.lock();
    if let Some(there) = Unpacked::take(&folder) {
        return Ok(there);
    }
    // what another version of the same file left, or a start that was cut short
    remove(cache, &mark);
    write_from().map_err(failed)?;
    let squash = Squash::open(path, elf.end).map_err(failed)?;
    let draft = cache.join(format!("{mark}-new-{}", std::process::id()));
    log(&format!("unpacking {}", path.display()));
    std::fs::create_dir(&draft).map_err(failed)?;
    if let Err(e) = squash.unpack_to(&draft).and_then(|_| std::fs::rename(&draft, &folder)) {
        let _ = std::fs::remove_dir_all(&draft);
        // where a folder can't be locked, another start may have been first
        return Unpacked::take(&folder).ok_or_else(|| failed(e));
    }
    Unpacked::take(&folder).ok_or_else(|| failed(std::io::ErrorKind::NotFound.into()))
}

/// Removes an AppImage's folders, but for those a game is running from. Returns whether none is left.
fn remove(cache: &Path, mark: &str) -> bool {
    let mut none = true;
    for old in std::fs::read_dir(cache).into_iter().flatten().flatten() {
        let name = old.file_name().to_string_lossy().into_owned();
        if !name.strip_prefix(mark).is_some_and(|rest| rest.starts_with('-')) {
            continue;
        }
        let free = File::open(old.path()).is_ok_and(|folder| {
            // half of it must never look like all of it
            let half = cache.join(format!("{mark}-new-old"));
            let gone = |folder: &Path| std::fs::remove_dir_all(folder).is_ok();
            folder.try_lock().is_ok() && if name.contains("-new-") { gone(&old.path()) } else {
                (!half.exists() || gone(&half)) && std::fs::rename(old.path(), &half).is_ok() && gone(&half)
            }
        });
        none &= free;
    }
    none
}

/// Removes what was unpacked from AppImages that have been deleted since.
pub fn tidy(cache: &Path) {
    // somebody who is unpacking is busy here: another time
    let Some(turn) = File::open(cache).ok().filter(|c| c.try_lock().is_ok()) else { return };
    for from in std::fs::read_dir(cache).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "from")) {
        let (Some(mark), Ok(mut path)) = (from.file_stem().and_then(|m| m.to_str()), std::fs::read(&from)) else { continue };
        let Some(end) = path.iter().position(|&b| b == 0) else { continue };
        let disk = String::from_utf8_lossy(&path[end + 1..]).parse().ok();
        path.truncate(end);
        let path = PathBuf::from(OsString::from_vec(path));
        if self::mark(&path) == mark && deleted(&path, disk) && remove(cache, mark) {
            log(&format!("removed what was unpacked from {}, which is gone", path.display()));
            let _ = std::fs::remove_file(&from);
        }
    }
    drop(turn);
}

/// It is gone, and not only the disk it was on: without that, what is left of the path is on another one, and where a disk
/// belongs there is an empty folder or none. A disk's number may change, so either will do.
fn deleted(path: &Path, disk: Option<u64>) -> bool {
    let gone = std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    let same_disk = || disk.is_some() && path.ancestors().skip(1).find_map(|p| std::fs::metadata(p).ok()).map(|m| m.dev()) == disk;
    gone && (same_disk() || path.parent().and_then(|p| std::fs::read_dir(p).ok()).is_some_and(|mut folder| folder.next().is_some()))
}

/// Whether what a game wrote says that it couldn't mount itself.
pub fn could_not_mount(said: &str) -> bool {
    said.contains("Cannot mount AppImage")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tidying() {
        let all = std::env::temp_dir().join(format!("linux-pogue-tidy-{}", std::process::id()));
        let (cache, games) = (all.join("unpacked"), all.join("games"));
        let app = |name: &str| games.join(name);
        std::fs::create_dir_all(&games).unwrap();
        std::fs::write(app("other"), "").unwrap();
        std::fs::write(app("kept"), "").unwrap();
        let here = std::fs::metadata(&all).unwrap().dev();
        let put = |path: &Path, disk: u64| {
            let folder = cache.join(format!("{}-1-2", mark(path)));
            std::fs::create_dir_all(folder.join("usr")).unwrap();
            std::fs::write(cache.join(format!("{}.from", mark(path))), format!("{}\0{disk}", path.display())).unwrap();
            folder
        };
        let (kept, gone, used) = (put(&app("kept"), here), put(&app("gone"), 0), put(&app("used"), 0));
        // on a disk that isn't there, with and without the folder it is put in
        std::fs::create_dir(all.join("disk")).unwrap();
        let (away, further) = (put(&all.join("disk/away"), 0), put(&all.join("no disk/away"), 0));
        let with_folder = put(&all.join("no folder/gone"), here);
        let playing = Unpacked::take(&used).unwrap();
        // a process another test has just made may still have the locks for a moment
        let tidy_until_gone = |folder: &Path| for _ in 0..100 {
            tidy(&cache);
            if !folder.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        tidy_until_gone(&gone);
        tidy_until_gone(&with_folder);
        assert!(!with_folder.exists());
        assert_eq!([&kept, &gone, &used, &away, &further].map(|f| f.join("usr").is_dir()), [true, false, true, true, true]);
        assert!(!cache.join(format!("{}.from", mark(&app("gone")))).exists());
        drop(playing);
        tidy_until_gone(&used);
        assert!(!used.exists() && kept.is_dir());
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 6);
        std::fs::remove_dir_all(&all).unwrap();
    }
}
