//! AppImages: they mount themselves with FUSE. Where that doesn't work they are unpacked to a folder of ours, once.
use crate::elf::Elf;
use crate::squash::Squash;
use crate::Problem;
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

/// The folder it is unpacked in: made now, or as it was left.
pub fn unpacked(path: &Path, elf: &Elf, cache: &Path) -> Result<PathBuf, Problem> {
    let failed = |e: std::io::Error| Problem::new(if e.kind() == std::io::ErrorKind::InvalidData { "damaged" } else { "cannot-unpack" }, format!("{}: {e}", path.display()));
    let about = std::fs::metadata(path).map_err(failed)?;
    if elf.appimage != 2 {
        return Err(Problem::new("cannot-unpack", format!("{} is of an old kind that only runs with FUSE", path.display())));
    }
    let place = path.to_string_lossy().bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
    let ours = format!("{place:016x}-");
    let folder = cache.join(format!("{ours}{:x}-{:x}", about.len(), about.mtime()));
    if folder.is_dir() {
        return Ok(folder);
    }
    std::fs::create_dir_all(cache).map_err(failed)?;
    // one at a time, whichever they are: a second start of the same one then finds it unpacked
    let turn = std::fs::File::open(cache).map_err(failed)?;
    let _ = turn.lock();
    if folder.is_dir() {
        return Ok(folder);
    }
    // what another version of the same file left, or a start that was cut short
    for old in std::fs::read_dir(cache).map_err(failed)?.flatten() {
        if old.file_name().to_string_lossy().starts_with(&ours) {
            let _ = std::fs::remove_dir_all(old.path());
        }
    }
    let squash = Squash::open(path, elf.end).map_err(failed)?;
    let draft = cache.join(format!("{ours}new-{}", std::process::id()));
    std::fs::create_dir(&draft).map_err(failed)?;
    if let Err(e) = squash.unpack_to(&draft).and_then(|_| std::fs::rename(&draft, &folder)) {
        let _ = std::fs::remove_dir_all(&draft);
        // where a folder can't be locked, another start may have been first
        return if folder.is_dir() { Ok(folder) } else { Err(failed(e)) };
    }
    Ok(folder)
}
