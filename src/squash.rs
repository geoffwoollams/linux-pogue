//! Reads the file system inside an AppImage (SquashFS 4.0), without running or mounting anything. Everything in it is
//! checked before it is believed: sizes, places, names, and how deep and how much there is.
use std::fs::File;
use std::io::{Error, ErrorKind, Read, Result, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex};

const META: usize = 8192;
const NONE: u32 = u32::MAX;
/// What a game's folder may have at most: files, and folders within each other.
const MOST_ENTRIES: usize = 500_000;
const DEEPEST: usize = 64;
/// What unpacking leaves free on the disk.
const SPARE: u64 = 1 << 30;

/// How many threads unpack: more only wait for the disk.
const MOST_THREADS: usize = 8;
/// How much one of them gets at once: blocks of a large file, or the ends of files.
const MOST_BLOCKS: usize = 8;
const MOST_ENDS: usize = 1000;
/// How many of those ends may be of files that are open already.
const MOST_HELD: usize = 16;

/// A part of a file on its way to the disk.
struct Piece {
    to: To,
    /// Where in the file.
    at: u64,
    from: From,
    left: u64,
}

enum To {
    /// One that is there and has its size.
    Made(Arc<File>),
    /// One that isn't there yet, of which this is everything.
    New(PathBuf, u32),
}

enum From {
    Block { at: u64, packed: u32 },
    End { fragment: u32, offset: usize },
}

/// New, so never through a link.
fn make(path: &Path, mode: u32) -> Result<File> {
    File::options().write(true).create_new(true).mode(mode & 0o755 | 0o600).open(path)
}

/// Deals the files out to the threads.
struct Plan<'a> {
    jobs: SyncSender<Vec<Piece>>,
    failed: &'a Mutex<Option<Error>>,
    /// Ends that are in the same block, which is then unpacked only once.
    ends: Vec<Piece>,
    held: usize,
    fragment: u32,
}

impl Plan<'_> {
    fn send(&self, job: Vec<Piece>) -> Result<()> {
        if self.failed.lock().unwrap().is_some() {
            return Err(Error::other("it has failed already"));
        }
        self.jobs.send(job).map_err(|_| Error::other("nobody unpacks any more"))
    }

    fn send_ends(&mut self) -> Result<()> {
        self.held = 0;
        let ends = std::mem::take(&mut self.ends);
        if ends.is_empty() { Ok(()) } else { self.send(ends) }
    }

    fn file(&mut self, node: &Node, path: PathBuf, block: u64) -> Result<()> {
        let Kind::File { start, size, fragment, offset, blocks } = &node.kind else { return Err(bad("not a file")) };
        if *size == 0 {
            return make(&path, node.mode).map(|_| ());
        }
        let whole = blocks.len() as u64 * block;
        let mut to = None;
        if !blocks.is_empty() {
            let file = make(&path, node.mode)?;
            // so that what is empty in it needs no writing
            file.set_len(*size)?;
            let file = Arc::new(file);
            let (mut at, mut job) = (*start, vec![]);
            for (i, &packed) in blocks.iter().enumerate() {
                let place = i as u64 * block;
                if packed & 0xff_ffff != 0 {
                    job.push(Piece { to: To::Made(file.clone()), at: place, from: From::Block { at, packed }, left: size - place });
                }
                at += u64::from(packed & 0xff_ffff);
                if job.len() == MOST_BLOCKS {
                    self.send(std::mem::take(&mut job))?;
                }
            }
            if !job.is_empty() {
                self.send(job)?;
            }
            to = Some(file);
        }
        if *size > whole {
            if self.fragment != *fragment || self.ends.len() >= MOST_ENDS || self.held >= MOST_HELD {
                self.send_ends()?;
                self.fragment = *fragment;
            }
            self.held += usize::from(to.is_some());
            let to = to.map_or_else(|| To::New(path, node.mode), To::Made);
            self.ends.push(Piece { to, at: whole, from: From::End { fragment: *fragment, offset: *offset }, left: size - whole });
        }
        Ok(())
    }
}

/// What may still be unpacked.
struct Left {
    entries: usize,
    bytes: u64,
}

fn bad(why: &str) -> Error {
    Error::new(ErrorKind::InvalidData, format!("the AppImage is damaged: {why}"))
}

fn u16_at(b: &[u8], at: usize) -> Result<usize> {
    Ok(u16::from_le_bytes(b.get(at..at + 2).ok_or_else(|| bad("cut short"))?.try_into().unwrap()) as usize)
}

fn u32_at(b: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(b.get(at..at + 4).ok_or_else(|| bad("cut short"))?.try_into().unwrap()))
}

fn u64_at(b: &[u8], at: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(b.get(at..at + 8).ok_or_else(|| bad("cut short"))?.try_into().unwrap()))
}

/// What is needed to read a file's contents, by several threads at once.
struct Blocks {
    file: File,
    start: u64,
    size: u64,
    block: usize,
    packing: usize,
    fragments: Vec<(u64, u32)>,
}

pub struct Squash {
    blocks: Blocks,
    root: u64,
    inodes: u64,
    directories: u64,
    /// The last metadata block and the last fragment unpacked, as most are read several times in turn.
    meta: std::cell::RefCell<(u64, Rc<Vec<u8>>, u64)>,
    fragment: std::cell::RefCell<(u32, Vec<u8>)>,
}

#[derive(Clone)]
pub enum Kind {
    Folder { block: u32, offset: usize, size: usize },
    File { start: u64, size: u64, fragment: u32, offset: usize, blocks: Vec<u32> },
    Link(PathBuf),
    /// A device or a socket: never made.
    Other,
}

#[derive(Clone)]
pub struct Node {
    pub mode: u32,
    pub kind: Kind,
}

impl Node {
    pub fn file_size(&self) -> Option<u64> {
        if let Kind::File { size, .. } = self.kind { Some(size) } else { None }
    }
}

impl Blocks {
    fn raw(&self, at: u64, size: usize) -> Result<Vec<u8>> {
        if at.checked_add(size as u64).is_none_or(|end| end > self.size) {
            return Err(bad("cut short"));
        }
        let mut data = vec![0; size];
        self.file.read_exact_at(&mut data, self.start + at)?;
        Ok(data)
    }

    fn unpack(&self, packed: &[u8], most: usize) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(most + 1);
        let limit = most as u64 + 1;
        match self.packing {
            1 => flate2::read::ZlibDecoder::new(packed).take(limit).read_to_end(&mut out)?,
            4 => lzma_rust2::XzReader::new(packed, false).take(limit).read_to_end(&mut out)?,
            6 => ruzstd::decoding::StreamingDecoder::new(packed).map_err(|e| bad(&e.to_string()))?.take(limit).read_to_end(&mut out)?,
            _ => return Err(Error::new(ErrorKind::Unsupported, "the AppImage is packed in a way that isn't known")),
        };
        if out.len() > most {
            return Err(bad("a part is too large"));
        }
        Ok(out)
    }

    /// One block of a file of which `left` bytes begin there.
    fn block_at(&self, at: u64, packed: u32, left: u64) -> Result<Vec<u8>> {
        let whole = left.min(self.block as u64) as usize;
        let on_disk = (packed & 0xff_ffff) as usize;
        if on_disk > self.block {
            return Err(bad("a part is too large"));
        }
        let mut data = if on_disk == 0 { vec![0; whole] } else { self.raw(at, on_disk)? };
        if on_disk != 0 && packed & 1 << 24 == 0 {
            data = self.unpack(&data, self.block)?;
        }
        if data.len() != whole {
            return Err(bad("a part of the wrong size"));
        }
        Ok(data)
    }

    /// The block that the ends of several files are in.
    fn fragment(&self, number: u32) -> Result<Vec<u8>> {
        let &(at, packed) = self.fragments.get(number as usize).ok_or_else(|| bad("an end that isn't there"))?;
        let on_disk = (packed & 0xff_ffff) as usize;
        if on_disk > self.block {
            return Err(bad("a part is too large"));
        }
        let data = self.raw(at, on_disk)?;
        if packed & 1 << 24 != 0 { Ok(data) } else { self.unpack(&data, self.block) }
    }

    /// One thread's work: until there is no more, or something went wrong.
    fn work(&self, line: &Mutex<Receiver<Vec<Piece>>>, failed: &Mutex<Option<Error>>) {
        let mut kept = (NONE, vec![]);
        loop {
            let job = line.lock().unwrap().recv();
            let Ok(job) = job else { return };
            // the others' jobs are taken all the same, or who deals them out would wait for ever
            if failed.lock().unwrap().is_some() {
                continue;
            }
            if let Err(e) = job.into_iter().try_for_each(|piece| self.write(piece, &mut kept)) {
                failed.lock().unwrap().get_or_insert(e);
            }
        }
    }

    fn write(&self, piece: Piece, kept: &mut (u32, Vec<u8>)) -> Result<()> {
        let block;
        let data = match piece.from {
            From::Block { at, packed } => {
                block = self.block_at(at, packed, piece.left)?;
                &block[..]
            }
            From::End { fragment, offset } => {
                if kept.0 != fragment {
                    *kept = (fragment, self.fragment(fragment)?);
                }
                end_in(&kept.1, offset, piece.left)?
            }
        };
        match piece.to {
            To::Made(file) => file.write_all_at(data, piece.at),
            To::New(path, mode) => make(&path, mode)?.write_all(data),
        }
    }
}

fn end_in(fragment: &[u8], offset: usize, left: u64) -> Result<&[u8]> {
    usize::try_from(left).ok().and_then(|l| fragment.get(offset..offset.checked_add(l)?)).ok_or_else(|| bad("an end that isn't there"))
}

impl Squash {
    /// `start` is where it begins in the file.
    pub fn open(path: &Path, start: u64) -> Result<Squash> {
        let file = File::open(path)?;
        let size = file.metadata()?.len().checked_sub(start).ok_or_else(|| bad("cut short"))?;
        let mut head = [0; 96];
        file.read_exact_at(&mut head, start)?;
        if &head[..4] != b"hsqs" || u16_at(&head, 28)? != 4 {
            return Err(bad("no file system in it"));
        }
        let block = u32_at(&head, 12)? as usize;
        if !block.is_power_of_two() || !(4096..=1 << 20).contains(&block) {
            return Err(bad("its block size"));
        }
        let mut squash = Squash {
            blocks: Blocks { file, start, size, block, packing: u16_at(&head, 20)?, fragments: vec![] }, root: u64_at(&head, 32)?, inodes: u64_at(&head, 64)?,
            directories: u64_at(&head, 72)?, meta: (u64::MAX, Rc::default(), 0).into(), fragment: (NONE, vec![]).into(),
        };
        let count = u32_at(&head, 16)? as usize;
        if count > MOST_ENTRIES {
            return Err(bad("too many files"));
        }
        let table = u64_at(&head, 80)?;
        for i in 0..count.div_ceil(512) {
            let at = u64_at(&squash.blocks.raw(table + i as u64 * 8, 8)?, 0)?;
            let (part, _) = squash.metadata(at)?;
            for entry in part.chunks_exact(16).take(count - i * 512) {
                squash.blocks.fragments.push((u64_at(entry, 0)?, u32_at(entry, 8)?));
            }
        }
        Ok(squash)
    }

    /// The metadata block at a place, and the place of the next.
    fn metadata(&self, at: u64) -> Result<(Rc<Vec<u8>>, u64)> {
        {
            let kept = self.meta.borrow();
            if kept.0 == at {
                return Ok((kept.1.clone(), kept.2));
            }
        }
        let head = u16_at(&self.blocks.raw(at, 2)?, 0)?;
        let size = head & 0x7fff;
        let data = self.blocks.raw(at + 2, size)?;
        let data = Rc::new(if head & 0x8000 != 0 { data } else { self.blocks.unpack(&data, META)? });
        let next = at + 2 + size as u64;
        *self.meta.borrow_mut() = (at, data.clone(), next);
        Ok((data, next))
    }

    /// `size` bytes of metadata from `offset` within the block at `at`, over as many blocks as it takes.
    fn read(&self, at: &mut u64, offset: &mut usize, size: usize) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(size.min(1 << 16));
        while out.len() < size {
            let (data, next) = self.metadata(*at)?;
            let part = data.get(*offset..).ok_or_else(|| bad("a place outside a block"))?;
            let part = &part[..part.len().min(size - out.len())];
            out.extend_from_slice(part);
            *offset += part.len();
            if *offset >= data.len() {
                if data.is_empty() {
                    return Err(bad("an empty block"));
                }
                (*at, *offset) = (next, 0);
            }
        }
        Ok(out)
    }

    pub fn root(&self) -> Result<Node> {
        self.node(self.root)
    }

    fn node(&self, place: u64) -> Result<Node> {
        let (mut at, mut offset) = (self.inodes + (place >> 16), (place & 0xffff) as usize);
        let mut more = |size: usize| self.read(&mut at, &mut offset, size);
        let head = more(16)?;
        let mode = u16_at(&head, 2)? as u32 & 0o777;
        let kind = match u16_at(&head, 0)? {
            1 => {
                let b = more(16)?;
                Kind::Folder { block: u32_at(&b, 0)?, size: u16_at(&b, 8)?, offset: u16_at(&b, 10)? }
            }
            8 => {
                let b = more(24)?;
                Kind::Folder { size: u32_at(&b, 4)? as usize, block: u32_at(&b, 8)?, offset: u16_at(&b, 18)? }
            }
            long @ (2 | 9) => {
                let (start, size, fragment, offset) = if long == 2 {
                    let b = more(16)?;
                    (u32_at(&b, 0)? as u64, u32_at(&b, 12)? as u64, u32_at(&b, 4)?, u32_at(&b, 8)?)
                } else {
                    let b = more(40)?;
                    (u64_at(&b, 0)?, u64_at(&b, 8)?, u32_at(&b, 28)?, u32_at(&b, 32)?)
                };
                let block = self.blocks.block as u64;
                let count = if fragment == NONE { size.div_ceil(block) } else { size / block };
                // each block has a size of 4 bytes written down
                if count * 4 > self.blocks.size {
                    return Err(bad("a file larger than possible"));
                }
                let blocks = more(count as usize * 4)?.chunks_exact(4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect();
                Kind::File { start, size, fragment, offset: offset as usize, blocks }
            }
            3 | 10 => {
                let size = u32_at(&more(8)?, 4)? as usize;
                if size > 4096 {
                    return Err(bad("a link too long"));
                }
                use std::os::unix::ffi::OsStringExt;
                Kind::Link(PathBuf::from(std::ffi::OsString::from_vec(more(size)?)))
            }
            4..=7 | 11..=14 => Kind::Other,
            _ => return Err(bad("an entry of no known kind")),
        };
        Ok(Node { mode, kind })
    }

    /// What is in a folder: names and where their entries are.
    pub fn list(&self, folder: &Node) -> Result<Vec<(String, u64)>> {
        let Kind::Folder { block, offset, size } = folder.kind else { return Ok(vec![]) };
        // the size counts three bytes for "." and ".."
        let Some(size) = size.checked_sub(3).filter(|&s| s > 0) else { return Ok(vec![]) };
        let (mut at, mut offset) = (self.directories + block as u64, offset);
        let data = self.read(&mut at, &mut offset, size.min(64 << 20))?;
        let (mut all, mut i) = (vec![], 0);
        while i < data.len() {
            let (count, base) = (u32_at(&data, i)? as usize + 1, u32_at(&data, i + 4)? as u64);
            i += 12;
            if count > 256 {
                return Err(bad("a folder"));
            }
            for _ in 0..count {
                let (within, size) = (u16_at(&data, i)? as u64, u16_at(&data, i + 6)? + 1);
                let name = data.get(i + 8..i + 8 + size).ok_or_else(|| bad("a folder"))?;
                i += 8 + size;
                let name = std::str::from_utf8(name).map_err(|_| bad("a name that isn't text"))?;
                if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']) {
                    return Err(bad("a name that isn't one"));
                }
                all.push((name.to_string(), base << 16 | within));
            }
        }
        Ok(all)
    }

    fn write_to(&self, node: &Node, out: &mut dyn Write) -> Result<()> {
        let Kind::File { start, size, fragment, offset, blocks } = &node.kind else { return Err(bad("not a file")) };
        let (mut at, mut left) = (*start, *size);
        for &packed in blocks {
            let data = self.blocks.block_at(at, packed, left)?;
            out.write_all(&data)?;
            at += u64::from(packed & 0xff_ffff);
            left -= data.len() as u64;
        }
        if left > 0 {
            out.write_all(&self.end(*fragment, *offset, left)?)?;
        }
        Ok(())
    }

    /// The end of a file, which shares a block with those of others.
    fn end(&self, fragment: u32, offset: usize, left: u64) -> Result<Vec<u8>> {
        let mut kept = self.fragment.borrow_mut();
        if kept.0 != fragment {
            *kept = (fragment, self.blocks.fragment(fragment)?);
        }
        Ok(end_in(&kept.1, offset, left)?.to_vec())
    }

    /// The part of a file that has the byte at `place`, and where that part begins.
    pub fn part(&self, node: &Node, place: u64) -> Result<(u64, Vec<u8>)> {
        let Kind::File { start, size, fragment, offset, blocks } = &node.kind else { return Err(bad("not a file")) };
        let block = self.blocks.block as u64;
        let (index, from) = ((place / block) as usize, place / block * block);
        let left = size.checked_sub(from).filter(|&l| l > 0).ok_or_else(|| bad("a place outside a file"))?;
        let data = match blocks.get(index) {
            Some(&packed) => self.blocks.block_at(start + blocks[..index].iter().map(|b| u64::from(b & 0xff_ffff)).sum::<u64>(), packed, left)?,
            None => self.end(*fragment, *offset, left)?,
        };
        Ok((from, data))
    }

    /// The entry at a path, through links that stay inside.
    pub fn find(&self, path: &Path) -> Result<Option<Node>> {
        let mut todo: Vec<String> = parts(path);
        todo.reverse();
        let mut trail = vec![self.root()?];
        let mut links = 0;
        while let Some(part) = todo.pop() {
            if part == ".." {
                if trail.len() > 1 {
                    trail.pop();
                }
                continue;
            }
            let Some((_, place)) = self.list(trail.last().unwrap())?.into_iter().find(|(name, _)| *name == part) else { return Ok(None) };
            let node = self.node(place)?;
            if let Kind::Link(to) = &node.kind {
                links += 1;
                if links > 20 || to.is_absolute() {
                    return Ok(None);
                }
                todo.extend(parts(to).into_iter().rev());
                continue;
            }
            trail.push(node);
        }
        Ok(trail.pop())
    }

    /// A file's contents, if it is there and not larger than `most`.
    pub fn file(&self, path: &Path, most: u64) -> Result<Option<Vec<u8>>> {
        let Some(node) = self.find(path)? else { return Ok(None) };
        let Some(size) = node.file_size() else { return Ok(None) };
        if size > most {
            return Ok(None);
        }
        let mut out = vec![];
        self.write_to(&node, &mut out)?;
        Ok(Some(out))
    }

    /// Everything, into a folder that is there and empty. No entry gets outside it: names are single ones, and no folder
    /// made here is a link.
    pub fn unpack_to(&self, folder: &Path) -> Result<()> {
        let mut disk: libc::statvfs = unsafe { std::mem::zeroed() };
        let place = std::ffi::CString::new(folder.as_os_str().as_bytes())?;
        if unsafe { libc::statvfs(place.as_ptr(), &mut disk) } != 0 {
            return Err(Error::last_os_error());
        }
        // a small file can say it holds more than any disk: some room is always left
        let room = (disk.f_bavail as u64).saturating_mul(disk.f_frsize as u64).saturating_sub(SPARE);
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(MOST_THREADS);
        let failed = Mutex::new(None);
        // a short line: what is in it is held in memory and as open files
        let (jobs, line) = sync_channel(threads);
        let blocks = &self.blocks;
        std::thread::scope(|scope| {
            let line = Arc::new(Mutex::new(line));
            let all: Vec<_> = (0..threads).map(|_| {
                let (line, failed) = (line.clone(), &failed);
                scope.spawn(move || blocks.work(&line, failed))
            }).collect();
            drop(line);
            let mut plan = Plan { jobs, failed: &failed, ends: vec![], held: 0, fragment: NONE };
            let done = self.root().and_then(|root| self.unpack_folder(&root, folder, 0, &mut Left { entries: MOST_ENTRIES, bytes: room }, &mut plan)).and_then(|_| plan.send_ends());
            if let Err(e) = done {
                failed.lock().unwrap().get_or_insert(e);
            }
            drop(plan);
            // the scope alone doesn't wait until they are gone, and one that is still there takes the signal that a game has ended
            for thread in all {
                if thread.join().is_err() {
                    failed.lock().unwrap().get_or_insert(Error::other("a thread failed"));
                }
            }
        });
        failed.into_inner().unwrap().map_or(Ok(()), Err)
    }

    fn unpack_folder(&self, node: &Node, folder: &Path, depth: usize, left: &mut Left, plan: &mut Plan) -> Result<()> {
        if depth > DEEPEST {
            return Err(bad("too many folders within each other"));
        }
        for (name, place) in self.list(node)? {
            left.entries = left.entries.checked_sub(1).ok_or_else(|| bad("too many files"))?;
            let (node, path) = (self.node(place)?, folder.join(name));
            match &node.kind {
                Kind::Folder { .. } => {
                    std::fs::create_dir(&path)?;
                    self.unpack_folder(&node, &path, depth + 1, left, plan)?;
                }
                Kind::File { size, .. } => {
                    left.bytes = left.bytes.checked_sub(*size).ok_or_else(|| Error::from(ErrorKind::StorageFull))?;
                    plan.file(&node, path, self.blocks.block as u64)?;
                }
                Kind::Link(to) => std::os::unix::fs::symlink(to, &path)?,
                Kind::Other => {}
            }
        }
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o755))?;
        Ok(())
    }
}

fn parts(path: &Path) -> Vec<String> {
    path.components().filter_map(|c| match c {
        Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
        Component::ParentDir => Some("..".into()),
        _ => None,
    }).collect()
}
