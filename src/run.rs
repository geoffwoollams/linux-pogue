//! Starts a game, stays until all of it has ended, and ends it when asked.
use crate::desk::{Desk, Wish};
use crate::elf::Elf;
use crate::info::{self, Choice, Kind};
use crate::pads::{Pads, Players};
use crate::saves::Home;
use crate::{appimage, tree, Problem};
use pogue_overlay::settings::Settings;
use std::fs::File;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{FileExt, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct Launch {
    pub path: PathBuf,
    pub program: Option<PathBuf>,
    pub title: String,
    pub folder: Option<PathBuf>,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub allow_run: bool,
    pub players: Players,
    pub options: Options,
}

/// What --set changes.
#[derive(Clone)]
pub struct Options {
    /// The game gets a home folder of its own in the data folder.
    pub own_home: bool,
    /// It chooses between Wayland and X11 itself, and there is no bar or menu if it takes Wayland.
    pub any_window: bool,
    /// Full screen (true) or a window (false), asked of its window as it comes; else as the game has it.
    pub full: Option<bool>,
    /// AppImages mount themselves where they can.
    pub mount: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options { own_home: false, any_window: false, full: None, mount: true }
    }
}

impl Options {
    pub fn home(&self) -> Home {
        let var = |name: &str| std::env::var_os(name).filter(|v| Path::new(v).is_absolute()).map(PathBuf::from);
        let home = if self.own_home { data_folder().join("home") } else { var("HOME").unwrap_or_else(|| "/".into()) };
        let within = |name: &str, usual: &str| if self.own_home { None } else { var(name) }.unwrap_or_else(|| home.join(usual));
        Home { data: within("XDG_DATA_HOME", ".local/share"), config: within("XDG_CONFIG_HOME", ".config"), home }
    }
}

pub fn data_folder() -> PathBuf {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(folder) = var("LINUX_POGUE_DATA") {
        return std::path::absolute(&folder).unwrap_or(folder);
    }
    var("XDG_DATA_HOME").filter(|p| p.is_absolute()).unwrap_or_else(|| var("HOME").unwrap_or_else(|| "/".into()).join(".local/share")).join("pogue/runnerdata/linux-pogue")
}

/// Never a reason to end, as eprintln! makes it when the disk is full.
pub fn log(line: &str) {
    let _ = writeln!(std::io::stderr(), "linux-pogue: {line}");
}

/// How the game is started, but for what differs between two tries.
struct Start {
    program: PathBuf,
    folder: PathBuf,
    args: Vec<String>,
    env: Vec<(String, String)>,
    /// It is an AppImage that mounts itself.
    mounts: bool,
    /// Or what it was unpacked to, which stays there as long as this does.
    _unpacked: Option<appimage::Unpacked>,
}

pub fn launch(mut launch: Launch) -> Result<(), Problem> {
    let data = data_folder();
    std::fs::create_dir_all(&data).map_err(|e| Problem::new("data-folder", format!("{}: {e}", data.display())))?;
    let game = info::game(&launch.path)?;
    let choice = match &launch.program {
        None => game.start().clone(),
        Some(wanted) => {
            let wanted = game.folder.join(wanted);
            game.choices.iter().find(|c| c.path == wanted).cloned().map_or_else(|| Ok(info::game(&wanted)?.start().clone()), Ok)?
        }
    };
    check(&choice)?;
    let locked = game.locked(&choice);
    if !locked.is_empty() {
        if !launch.allow_run {
            return Err(Problem::new("not-executable", format!("{} may not be run as a program yet (--allow-run changes that)", locked[0].display())));
        }
        for path in &locked {
            allow(path)?;
        }
    }
    let mut start = prepare(&launch, &choice, &data)?;
    let title = if launch.title.is_empty() { game.name.clone() } else { launch.title.clone() };

    let log_file = to_log(&data);
    log(&format!("{} {}", env!("CARGO_PKG_VERSION"), start.program.display()));
    tree::adopt();
    let signals = Signals::new().map_err(|e| Problem::new("failed", e.to_string()))?;
    let settings = settings(&data, title.clone());
    let wanted = settings.menu || settings.bar;
    let desk = if wanted && !launch.options.any_window && std::env::var_os("DISPLAY").is_some_and(|d| !d.is_empty()) {
        Desk::new(settings.clone(), launch.players.keyboard()).map_err(|e| log(&format!("no title bar or menu: {e}"))).ok()
    } else {
        None
    };
    let had_desk = desk.is_some();
    let mut run = Run { signals, log: log_file, desk, pads: Pads::new(launch.players.clone()), data, title, first: None, status: None, ended: None, left: true, alone: None, stop: Stop::default(), paused: None, stopped: false, stop_again: None };
    if let Some(desk) = &mut run.desk {
        desk.wanted = launch.options.full;
        if settings.icon.is_none() {
            if let Some(icon) = game.write_icon(&run.data.join("icons")).filter(|i| i.extension().is_some_and(|e| e != "svg")) {
                desk.set_icon(icon);
            }
        }
    }
    let begun = Instant::now();
    run.start(&start, had_desk)?;
    // not before the game is on its way
    let cache = run.data.join("unpacked");
    std::thread::spawn(move || appimage::tidy(&cache));
    run.serve();
    if start.mounts && !run.seen() && run.failed() && !run.stop.asked() && begun.elapsed() < Duration::from_secs(20) && appimage::could_not_mount(&run.said()) {
        log("it couldn't mount itself: once more, unpacked");
        launch.options.mount = false;
        start = prepare(&launch, &choice, &run.data)?;
        if run.signals.read().0 {
            return Ok(()); // asked to end meanwhile
        }
        run.status = None;
        run.start(&start, had_desk)?;
        run.serve();
    }
    // one that speaks only Wayland, and wasn't told where that is
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|w| !w.is_empty());
    if had_desk && wayland && !run.seen() && run.failed() && !run.stop.asked() && begun.elapsed() < Duration::from_secs(20) {
        log("it ended without a window: once more, as it would start without a title bar and menu");
        run.desk = None;
        run.status = None;
        run.start(&start, false)?;
        run.serve();
    }
    let status = run.status;
    log(&match status {
        Some(s) => format!("the game has ended: {s}"),
        None => "the game has ended".into(),
    });
    if run.stop.asked() || !run.failed() {
        return Ok(());
    }
    let why = status.map(|s| s.to_string()).unwrap_or_default();
    Err(match status.and_then(|s| s.signal()) {
        Some(_) => Problem::new("crashed", format!("the game crashed: {why}")),
        None if run.seen() => return Ok(()), // many end with some number or other
        None if run.library().is_some() => Problem::new("missing-library", format!("the game needs {}, which this system doesn't have", run.library().unwrap())),
        None => Problem::new("failed", format!("the game ended at once: {why}; log.txt has what it said")),
    })
}

fn check(choice: &Choice) -> Result<(), Problem> {
    if choice.runs_here || choice.kind == Kind::Script {
        return Ok(());
    }
    let path = choice.path.display();
    match Elf::read(&choice.path).and_then(|e| e.loader).filter(|l| !l.exists()) {
        Some(loader) if choice.cpu == std::env::consts::ARCH || choice.cpu == "i686" && cfg!(target_arch = "x86_64") => {
            Err(Problem::new("missing-loader", format!("{path} ({}) needs {}, which this system doesn't have", choice.cpu, loader.display())))
        }
        _ => Err(Problem::new("wrong-cpu", format!("{path} is for {}, this computer is {}", choice.cpu, std::env::consts::ARCH))),
    }
}

fn allow(path: &Path) -> Result<(), Problem> {
    let set = || {
        let mode = std::fs::metadata(path)?.permissions().mode();
        // for those who may read it
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode | 0o100 | (mode & 0o044) >> 2))
    };
    set().map_err(|e| Problem::new("cannot-allow", format!("{} can't be made a program: {e}", path.display())))
}

fn prepare(launch: &Launch, choice: &Choice, data: &Path) -> Result<Start, Problem> {
    let folder = match &launch.folder {
        Some(folder) => std::path::absolute(folder).ok().filter(|f| f.is_dir()).ok_or_else(|| Problem::new("missing", format!("{} is not a folder", folder.display())))?,
        None => choice.path.parent().unwrap_or(Path::new("/")).into(),
    };
    let (mut program, mut env, mut mounts, mut kept) = (choice.path.clone(), vec![], true, None);
    let text = |p: &Path| p.to_string_lossy().into_owned();
    if let Some(elf) = Elf::read(&choice.path).filter(|_| choice.kind == Kind::AppImage) {
        if !launch.options.mount || !appimage::mounts(&choice.path, &elf) {
            let unpacked = appimage::unpacked(&choice.path, &elf, &data.join("unpacked"))?;
            program = unpacked.folder.join("AppRun");
            // as it would set them itself
            env = vec![("APPDIR".into(), text(&unpacked.folder)), ("APPIMAGE".into(), text(&choice.path)), ("ARGV0".into(), text(&choice.path)), ("OWD".into(), text(&folder))];
            (mounts, kept) = (false, Some(unpacked));
        }
    } else {
        mounts = false;
    }
    if launch.options.own_home {
        let home = launch.options.home();
        for (name, path) in [("HOME", home.home.clone()), ("XDG_DATA_HOME", home.data.clone()), ("XDG_CONFIG_HOME", home.config.clone()),
            ("XDG_CACHE_HOME", home.home.join(".cache")), ("XDG_STATE_HOME", home.home.join(".local/state"))] {
            std::fs::create_dir_all(&path).map_err(|e| Problem::new("data-folder", format!("{}: {e}", path.display())))?;
            env.push((name.into(), text(&path)));
        }
        // what else is found by the home folder, and is the desktop's
        if std::env::var_os("XAUTHORITY").is_none() {
            if let Some(own) = std::env::var_os("HOME").map(|h| Path::new(&h).join(".Xauthority")).filter(|p| p.exists()) {
                env.push(("XAUTHORITY".into(), text(&own)));
            }
        }
    }
    env.extend(launch.env.iter().cloned());
    Ok(Start { program, folder, args: launch.args.clone(), env, mounts, _unpacked: kept })
}

/// What is written goes to log.txt from here, the game's too. The one before is kept.
fn to_log(data: &Path) -> Option<File> {
    let path = data.join("log.txt");
    let _ = std::fs::rename(&path, data.join("log.old.txt"));
    // both write at its end, so neither writes over the other
    let file = File::options().read(true).create(true).append(true).open(&path).ok()?;
    unsafe { libc::dup2(file.as_raw_fd(), 2) };
    Some(file)
}

fn settings(data: &Path, title: String) -> Settings {
    let get = |name: &str| std::env::var(name).ok();
    let mut settings = Settings::from_environment(get, log);
    if settings.title.is_empty() {
        settings.title = title;
    }
    // a game isn't made to stand still unless the player wants that
    settings.pause = match get("POGUE_OVERLAY_PAUSE").as_deref() {
        None | Some("") => std::fs::read_to_string(data.join("pause")).is_ok_and(|p| p.trim() == "1"),
        Some(set) => set != "0",
    };
    settings
}

struct Signals(OwnedFd);

impl Signals {
    fn new() -> std::io::Result<Signals> {
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            for signal in [libc::SIGCHLD, libc::SIGCONT, libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
                libc::sigaddset(&mut set, signal);
            }
            libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
            let fd = libc::signalfd(-1, &set, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK);
            if fd < 0 { Err(std::io::Error::last_os_error()) } else { Ok(Signals(OwnedFd::from_raw_fd(fd))) }
        }
    }

    /// Whether since the last time this program was asked to end, and whether it was stopped and goes on.
    fn read(&self) -> (bool, bool) {
        let (mut asked, mut again) = (false, false);
        let mut info: libc::signalfd_siginfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of_val(&info);
        while unsafe { libc::read(self.0.as_raw_fd(), (&raw mut info).cast(), size) } == size as isize {
            match info.ssi_signo as i32 {
                libc::SIGCHLD => {}
                libc::SIGCONT => again = true,
                _ => asked = true,
            }
        }
        (asked, again)
    }
}

/// Until there is something to read, or that time if there is one.
fn wait(files: &[RawFd], until: Option<Instant>) {
    let mut fds: Vec<libc::pollfd> = files.iter().map(|&fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();
    let time = until.map_or(-1, |t| t.saturating_duration_since(Instant::now()).as_micros().div_ceil(1000) as i32);
    unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, time) };
}

/// Ending a game: its windows are asked, then its processes, and what is left then is ended by force.
#[derive(Default)]
struct Stop {
    /// Its windows were asked. With `true` its processes are too, soon after.
    windows: Option<(Instant, bool)>,
    processes: Option<Instant>,
}

impl Stop {
    fn asked(&self) -> bool {
        self.windows.is_some() || self.processes.is_some()
    }
}

struct Run {
    signals: Signals,
    /// Not by its name: another start gives that to a log of its own.
    log: Option<File>,
    desk: Option<Desk>,
    pads: Pads,
    data: PathBuf,
    title: String,
    first: Option<i32>,
    /// How the first process ended, and when.
    status: Option<ExitStatus>,
    ended: Option<Instant>,
    /// Something of it is still running.
    left: bool,
    /// Since when nothing of the game is to be seen, though processes are left.
    alone: Option<Instant>,
    stop: Stop,
    /// When the game is to stand still; and that it does.
    paused: Option<Instant>,
    stopped: bool,
    /// Until when it is told again and again to stand still.
    stop_again: Option<Instant>,
}

impl Run {
    fn start(&mut self, start: &Start, for_x11: bool) -> Result<(), Problem> {
        let mut c = Command::new(&start.program);
        c.args(&start.args).current_dir(&start.folder).stdin(Stdio::null());
        // its log is ours; what this program says on stdout is for who started it
        if let Some((out, err)) = self.log.as_ref().and_then(|log| Some((log.try_clone().ok()?, log.try_clone().ok()?))) {
            c.stdout(out).stderr(err);
        }
        if for_x11 {
            for (name, value) in [("SDL_VIDEODRIVER", "x11"), ("SDL_VIDEO_DRIVER", "x11"), ("GDK_BACKEND", "x11"), ("QT_QPA_PLATFORM", "xcb"), ("XDG_SESSION_TYPE", "x11"),
                ("ELECTRON_OZONE_PLATFORM_HINT", "x11"), ("SDL_VIDEO_MINIMIZE_ON_FOCUS_LOSS", "0")] {
                c.env(name, value);
            }
            c.env_remove("WAYLAND_DISPLAY");
        }
        c.envs(start.env.iter().map(|(n, v)| (n, v)));
        unsafe {
            c.pre_exec(|| {
                let mut none: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut none);
                libc::pthread_sigmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
                libc::signal(libc::SIGPIPE, libc::SIG_DFL);
                Ok(())
            });
        }
        let child = c.spawn().map_err(|e| Problem::new("failed", format!("{} can't be started: {e}", start.program.display())))?;
        self.first = Some(child.id() as i32);
        (self.ended, self.alone) = (None, None);
        Ok(())
    }

    fn seen(&self) -> bool {
        self.desk.as_ref().is_some_and(|d| d.seen)
    }

    fn failed(&self) -> bool {
        self.status.is_some_and(|s| !s.success())
    }

    /// The beginning of what it wrote.
    fn said(&self) -> String {
        let mut said = vec![0; LOG_PART as usize];
        let mut size = 0;
        while let Some(more) = self.log.as_ref().and_then(|log| log.read_at(&mut said[size..], size as u64).ok()).filter(|&n| n > 0) {
            size += more;
        }
        String::from_utf8_lossy(&said[..size]).into_owned()
    }

    /// The library that wasn't found when it was started, by what the system's loader says of it.
    fn library(&self) -> Option<String> {
        let said = self.said();
        let name = said.split_once("error while loading shared libraries: ")?.1.split([':', '\n']).next()?;
        Some(name.chars().take(100).collect())
    }

    /// Until all of the game has ended.
    fn serve(&mut self) {
        let mut look_at_log = Instant::now() + LOG_EVERY;
        loop {
            let (asked, again) = self.signals.read();
            if again && self.stopped {
                self.stop_again = Some(Instant::now() + Duration::from_secs(1));
            }
            if asked {
                self.end(true);
            }
            self.reap();
            if self.over() {
                break;
            }
            let now = Instant::now();
            if look_at_log <= now {
                self.log.iter().for_each(|log| shorten(log, LOG_MOST));
                look_at_log = now + LOG_EVERY;
            }
            // all of us were made to go on, but the player's pause isn't over; the game may hear of it later than this program
            let stop_again = self.stop_again.is_some() && self.stopped;
            if stop_again {
                tree::signal(libc::SIGSTOP);
            }
            self.stop_again.take_if(|t| *t <= now);
            // what ends tells of it by itself; what stays behind, or doesn't want to go, is looked at now and then
            let mut until = (self.ended.is_some() || self.stop.asked()).then(|| now + Duration::from_secs(1));
            if stop_again {
                until = Some(now + Duration::from_millis(50));
            }
            if let Some(desk) = &mut self.desk {
                match desk.work(&mut self.pads) {
                    Ok(next) => until = until.into_iter().chain(next).min(),
                    Err(e) => {
                        // the game may well go on without us
                        log(&format!("the title bar and menu are gone: {e}"));
                        self.desk = None;
                        self.pads.give_back();
                        self.pause(false);
                    }
                }
            }
            for wish in self.desk.as_mut().map(|d| std::mem::take(&mut d.wishes)).unwrap_or_default() {
                self.grant(wish);
                until = Some(now);
            }
            if self.paused.is_some_and(|t| t <= now) {
                self.stand_still();
            }
            self.go_on_ending();
            let mut files = vec![self.signals.0.as_raw_fd()];
            if let Some(desk) = &self.desk {
                files.push(desk.conn.stream().as_raw_fd());
                files.extend(self.pads.files());
            }
            let more = [self.paused, self.stop.processes.map(|t| t + FORCE), self.stop.windows.filter(|w| w.1).map(|w| w.0 + ASK)];
            wait(&files, more.into_iter().flatten().filter(|t| *t > now).chain(until).chain([look_at_log]).min());
        }
        self.pause(false);
        self.log.iter().for_each(|log| shorten(log, LOG_MOST));
    }

    fn reap(&mut self) {
        loop {
            let mut status = 0;
            let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
            if pid <= 0 {
                // one whose parent has ended is this program's child, so without children there is nobody
                self.left = pid == 0;
                return;
            }
            if Some(pid) == self.first {
                self.status = Some(ExitStatus::from_raw(status));
                self.ended = Some(Instant::now());
            }
        }
    }

    fn over(&mut self) -> bool {
        if self.ended.is_none() {
            return false;
        }
        if !self.left {
            return true;
        }
        // a game's helpers may stay for ever; a start script's game may take long to show itself
        if self.desk.as_ref().is_some_and(|d| d.seen && !d.has_game()) {
            let since = *self.alone.get_or_insert_with(Instant::now);
            if since.elapsed() > Duration::from_secs(10) {
                log("the game's windows are gone, and what is left of it shows nothing: that stays");
                return true;
            }
        } else {
            self.alone = None;
        }
        false
    }

    fn grant(&mut self, wish: Wish) {
        match wish {
            Wish::Pause(pause) => self.pause(pause),
            Wish::PauseSetting(pause) => {
                let _ = std::fs::write(self.data.join("pause"), if pause { "1\n" } else { "0\n" });
            }
            Wish::Quit => self.end(false),
            Wish::Screenshot => {
                let path = self.picture_path();
                let desk = self.desk.as_mut().unwrap();
                let done = desk.screenshot(&path);
                match &done {
                    Ok(()) => log(&format!("a screenshot: {}", path.display())),
                    Err(e) => log(&format!("no screenshot: {e}")),
                }
                desk.screenshot_result(done.is_ok());
            }
        }
    }

    /// The player's own folder for screenshots.
    fn picture_path(&self) -> PathBuf {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into()));
        let config = std::env::var_os("XDG_CONFIG_HOME").map_or(home.join(".config"), PathBuf::from);
        let named = crate::engine::text(&config.join("user-dirs.dirs")).and_then(|t| {
            let line = t.lines().find_map(|l| l.trim().strip_prefix("XDG_PICTURES_DIR=").map(|v| v.trim_matches('"').to_string()))?;
            Some(match line.strip_prefix("$HOME/") { Some(within) => home.join(within), None => PathBuf::from(line) })
        });
        let folder = named.filter(|p| p.is_absolute()).unwrap_or(home.join("Pictures")).join("Screenshots");
        let mut name: String = self.title.chars().map(|c| if c == '/' || c.is_control() { '_' } else { c }).take(100).collect();
        if name.is_empty() || name.starts_with('.') {
            name = format!("Game{name}");
        }
        let time = now();
        (1..).map(|i| folder.join(if i == 1 { format!("{name} {time}.png") } else { format!("{name} {time} {i}.png") })).find(|p| !p.exists()).unwrap()
    }

    fn pause(&mut self, pause: bool) {
        if pause {
            // it first gets to see that it hasn't the focus any more, and to let go of the mouse
            self.paused = Some(Instant::now() + Duration::from_millis(250));
            return;
        }
        self.paused = None;
        if std::mem::take(&mut self.stopped) {
            tree::signal(libc::SIGCONT);
        }
    }

    fn stand_still(&mut self) {
        self.paused = None;
        if !self.stopped {
            if self.stop.asked() || tree::on_a_network() {
                log("not paused: the game uses the network, or is ending");
                return;
            }
            self.stopped = true;
            tree::signal(libc::SIGSTOP);
        }
    }

    /// `soon`: this program was asked to end, so it can't wait for the player's answer to a question of the game's.
    fn end(&mut self, soon: bool) {
        self.pause(false);
        let again = self.stop.windows.is_some() && !soon;
        let asked = !again && self.desk.as_mut().is_some_and(|d| d.ask_to_close());
        log(if asked { "asking the game to close" } else { "ending the game" });
        if asked {
            self.stop.windows = Some((Instant::now(), soon));
        } else {
            self.end_processes();
        }
    }

    fn end_processes(&mut self) {
        if self.stop.processes.is_none() {
            self.stop.processes = Some(Instant::now());
            tree::signal(libc::SIGTERM);
            tree::signal(libc::SIGCONT);
        }
    }

    fn go_on_ending(&mut self) {
        if let Some(since) = self.stop.processes {
            if since.elapsed() >= FORCE {
                tree::signal(libc::SIGKILL);
            }
        } else if let Some((since, soon)) = self.stop.windows {
            let silent = self.desk.as_mut().is_none_or(|d| !d.answers());
            let stuck = silent && since.elapsed() >= STUCK;
            let gone = since.elapsed() >= ASK && self.ended.is_some() && self.desk.as_ref().is_none_or(|d| !d.has_game());
            if soon && since.elapsed() >= ASK || stuck || gone {
                self.end_processes();
            }
        }
    }
}

/// How large the log gets before its middle is left out, how often that is looked at, and what is kept of each end.
const LOG_MOST: u64 = 32 << 20;
const LOG_EVERY: Duration = Duration::from_secs(60);
const LOG_PART: u64 = 1 << 20;

/// A game may write without end. All write at the end of the file, so it can be cut while they do.
fn shorten(mut file: &File, most: u64) {
    let mut short = || -> std::io::Result<()> {
        let size = file.metadata()?.len();
        if size <= most.max(LOG_PART * 2) {
            return Ok(());
        }
        let mut last = vec![0; LOG_PART as usize];
        file.read_exact_at(&mut last, size - LOG_PART)?;
        file.set_len(LOG_PART)?;
        let mut end = format!("\nlinux-pogue: {} MB are left out here\n", (size - LOG_PART * 2) >> 20).into_bytes();
        end.extend(last);
        file.write_all(&end)
    };
    let _ = short();
}

/// How long a game's windows have to close, its processes to end, and how long it may give no sign of life.
const ASK: Duration = Duration::from_secs(5);
const FORCE: Duration = Duration::from_secs(8);
const STUCK: Duration = Duration::from_secs(10);

fn now() -> String {
    unsafe {
        let (time, mut parts) = (libc::time(std::ptr::null_mut()), std::mem::zeroed::<libc::tm>());
        libc::localtime_r(&time, &mut parts);
        format!("{:04}-{:02}-{:02} {:02}-{:02}-{:02}", parts.tm_year + 1900, parts.tm_mon + 1, parts.tm_mday, parts.tm_hour, parts.tm_min, parts.tm_sec)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_log() {
        let path = std::env::temp_dir().join(format!("linux-pogue-log-{}", std::process::id()));
        let mut game = File::options().read(true).create(true).append(true).open(&path).unwrap();
        let line = "the same again and again\n";
        game.write_all(b"first\n").unwrap();
        game.write_all(line.repeat(100_000).as_bytes()).unwrap();
        let whole = std::fs::metadata(&path).unwrap().len();
        shorten(&game, whole);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), whole);
        shorten(&game, whole - 1);
        game.write_all(b"last\n").unwrap();
        let log = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(log.starts_with("first\n") && log.ends_with("again\nlast\n") && log.contains("left out here"));
        assert!((log.len() as u64) < LOG_PART * 2 + 200 && !log.contains('\0'));
    }
}
