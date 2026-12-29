//! The desktop: finds the game's window, puts the title bar above it, and the menu over it when that is asked for. The
//! game's window stays the desktop's own: it is moved, made full screen and closed as any other. X11, which on Wayland
//! means XWayland, since only there may a program see where another one's window is.
use crate::canvas::{picture, Canvas, Fail, Looks, Rect};
use crate::pads::Pads;
use crate::run::log;
use crate::tree;
use crate::unread::Unread;
use pogue_overlay::overlay::{key, Action, Overlay, Spot};
use pogue_overlay::settings::Settings;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::cursor::Handle as Cursors;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::res::{self, ConnectionExt as _};
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xkb::{self, ConnectionExt as _};
use x11rb::protocol::xproto::*;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

const ESCAPE: u8 = 9;
/// How wide the edges are by which a window is resized, at 100 %.
const EDGE: f32 = 6.0;

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        WM_PROTOCOLS, WM_DELETE_WINDOW, WM_CHANGE_STATE, WM_STATE, UTF8_STRING, _MOTIF_WM_HINTS, GAMESCOPE_EXTERNAL_OVERLAY,
        _NET_WM_NAME, _NET_WM_PID, _NET_WM_PING, _NET_WM_STATE, _NET_WM_STATE_FULLSCREEN, _NET_WM_STATE_HIDDEN, _NET_WM_STATE_MAXIMIZED_VERT,
        _NET_WM_STATE_MAXIMIZED_HORZ, _NET_WM_STATE_SKIP_TASKBAR, _NET_WM_STATE_SKIP_PAGER, _NET_WM_WINDOW_TYPE, _NET_WM_WINDOW_TYPE_NORMAL, _NET_WM_WINDOW_TYPE_UTILITY,
        _NET_WM_MOVERESIZE, _NET_ACTIVE_WINDOW, _NET_CLIENT_LIST, _NET_SUPPORTING_WM_CHECK, _NET_WORKAREA, _NET_WM_CM_S0,
    }
}

/// The game's window.
struct Game {
    window: Window,
    place: Rect,
    full: bool,
    hidden: bool,
    resizable: bool,
    /// How the desktop was asked to dress it, before its own title bar was taken off.
    dress: Option<Vec<u32>>,
    /// Maximised, which here is as large as fits under the bar; and where it was before.
    before: Option<Rect>,
    /// How often it was moved to make room for the bar.
    moved: u32,
}

/// What the program has to do about the game itself.
#[derive(Debug, PartialEq)]
pub enum Wish {
    Pause(bool),
    PauseSetting(bool),
    Screenshot,
    Quit,
}

pub struct Desk {
    pub conn: RustConnection,
    root: Window,
    atoms: Atoms,
    looks: Looks,
    /// Nothing mixes windows.
    solid: bool,
    gamescope: bool,
    gnome: bool,
    /// There is a window manager.
    managed: bool,
    overlay: Overlay,
    canvas: Option<Canvas>,
    game: Option<Game>,
    scale: f32,
    started: Instant,
    pub seen: bool,
    dirty: bool,
    /// Until when the menu slides out.
    closing: Option<Instant>,
    /// When the overlay's picture changes by itself, and when it was drawn last.
    changes: Option<Instant>,
    drawn: Instant,
    focus: bool,
    /// Holding keyboard and mouse rather than having the focus, since when, and until when that is tried.
    holding: bool,
    hold_until: Option<Instant>,
    /// The game puts itself away when it isn't in front, so it stays there.
    puts_itself_away: bool,
    opened: Option<Instant>,
    focus_by: Option<Instant>,
    focus_when_shown: bool,
    time: Timestamp,
    /// Shift+Esc seen, though the game holds the keyboard.
    raw_escape: Option<Instant>,
    /// The keys that are down, and when each last said so: it does again and again while it is held.
    down: HashMap<u8, u32>,
    raw_shift: bool,
    /// When to ask which keys are down.
    look_at_keys: Option<Instant>,
    keyboard: bool,
    pointer: (i32, i32),
    pointer_went: Instant,
    look_at_pointer: Instant,
    look_for_windows: Option<Instant>,
    settle: Option<Instant>,
    drag: Option<(i16, i16, u32)>,
    ponged: bool,
    /// Where the game's windows don't answer, whether it still reads what it is sent.
    unread: Option<Unread>,
    /// Came while something else was waited for, and is still to be looked at.
    early: Option<Event>,
    pub wishes: Vec<Wish>,
    cursors: Option<[Cursor; 5]>,
    /// "full_screen" or "window", asked of the game's window once.
    pub wanted: Option<bool>,
}

fn soon(ms: u64) -> Option<Instant> {
    Some(Instant::now() + Duration::from_millis(ms))
}

fn due(at: &mut Option<Instant>) -> bool {
    at.take_if(|t| *t <= Instant::now()).is_some()
}

impl Desk {
    pub fn new(settings: Settings, keyboard: bool) -> Result<Desk, Fail> {
        let (conn, screen) = x11rb::connect(None)?;
        let root = conn.setup().roots[screen].root;
        let atoms = Atoms::new(&conn)?.reply()?;
        conn.render_version()?;
        conn.res_query_version(1, 2)?.reply()?;
        conn.randr_query_version(1, 5)?.reply()?;
        let looks = Looks::new(&conn, screen)?;
        conn.change_window_attributes(root, &ChangeWindowAttributesAux::new().event_mask(EventMask::SUBSTRUCTURE_NOTIFY | EventMask::PROPERTY_CHANGE))?;
        // a key that is held is told of once more and more, not as let go each time
        if conn.xkb_use_extension(1, 0)?.reply().is_ok() {
            let auto = xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT;
            conn.xkb_per_client_flags(xkb::ID::USE_CORE_KBD.into(), auto, auto, 0u32.into(), 0u32.into(), 0u32.into())?.reply()?;
        }
        let resources = x11rb::resource_manager::new_from_default(&conn)?;
        let dpi = resources.get_string("Xft.dpi", "").and_then(|d| d.trim().parse::<f32>().ok()).filter(|d| (48.0..=768.0).contains(d));
        let cursors = Cursors::new(&conn, screen, &resources)?.reply().ok().and_then(|h| {
            let mut all = ["left_ptr", "sb_h_double_arrow", "sb_v_double_arrow", "bottom_right_corner", "bottom_left_corner"].iter().map(|n| h.load_cursor(&conn, n).ok());
            Some([all.next()??, all.next()??, all.next()??, all.next()??, all.next()??])
        });
        let solid = conn.get_selection_owner(atoms._NET_WM_CM_S0)?.reply()?.owner == x11rb::NONE;
        let gamescope = pogue_overlay::settings::in_gamescope(|n| std::env::var(n).ok());
        if keyboard && settings.menu {
            // Shift+Esc doesn't reach the game, unless that holds the keyboard; then only this sees that it was pressed
            for locks in [ModMask::default(), ModMask::LOCK, ModMask::M2, ModMask::LOCK | ModMask::M2] {
                conn.grab_key(false, root, ModMask::SHIFT | locks, ESCAPE, GrabMode::ASYNC, GrabMode::ASYNC)?;
            }
            if conn.xinput_xi_query_version(2, 2)?.reply().is_ok() {
                let mask = xinput::EventMask { deviceid: xinput::Device::ALL_MASTER.into(), mask: vec![xinput::XIEventMask::RAW_KEY_PRESS | xinput::XIEventMask::RAW_KEY_RELEASE] };
                conn.xinput_xi_select_events(root, &[mask])?;
            }
        }
        let overlay = Overlay::new(settings, |n| std::env::var(n).ok(), Box::new(log));
        let now = Instant::now();
        let mut desk = Desk {
            conn, root, atoms, looks, solid, gamescope, gnome: false, managed: false, overlay, canvas: None, game: None, scale: dpi.map_or(1.0, |d| d / 96.0), started: now, seen: false,
            dirty: false, closing: None, changes: None, drawn: now, focus: false, holding: false, hold_until: None, puts_itself_away: gamescope, opened: None, focus_by: None, focus_when_shown: false, time: x11rb::CURRENT_TIME,
            raw_escape: None, down: HashMap::new(), raw_shift: false, look_at_keys: None, keyboard, pointer: (-1, -1), pointer_went: now, look_at_pointer: now, look_for_windows: Some(now), settle: None, drag: None, ponged: true, unread: None, early: None,
            wishes: vec![], cursors, wanted: None,
        };
        desk.overlay.set_screenshot(true);
        // so that the bar's height is known from the start
        desk.overlay.set_size(0, 0, desk.scale);
        desk.look_for_manager();
        if let Some(&manager) = desk.words(root, desk.atoms._NET_SUPPORTING_WM_CHECK, AtomEnum::WINDOW).first() {
            let name = desk.conn.get_property(false, manager, desk.atoms._NET_WM_NAME, AtomEnum::ANY, 0, 64)?.reply().map(|r| r.value).unwrap_or_default();
            desk.gnome = [&b"GNOME"[..], b"Mutter"].iter().any(|n| name.starts_with(n));
        }
        desk.conn.flush()?;
        Ok(desk)
    }

    pub fn has_game(&self) -> bool {
        self.game.is_some()
    }

    /// The game's own picture, where none was given.
    pub fn set_icon(&mut self, path: std::path::PathBuf) {
        self.overlay.set_icon(pogue_overlay::overlay::Source::File(path));
    }

    pub fn screenshot_result(&mut self, worked: bool) {
        self.overlay.screenshot_result(worked);
    }

    // ---- asking the X server

    fn words(&self, window: Window, name: impl Into<u32>, kind: impl Into<u32>) -> Vec<u32> {
        let ask = self.conn.get_property(false, window, name.into(), kind.into(), 0, 4096);
        ask.ok().and_then(|c| c.reply().ok()).and_then(|r| r.value32().map(|v| v.collect())).unwrap_or_default()
    }

    fn atoms_of(&self, window: Window, name: Atom) -> Vec<u32> {
        self.words(window, name, AtomEnum::ATOM)
    }

    fn look_for_manager(&mut self) {
        self.managed = !self.words(self.root, self.atoms._NET_SUPPORTING_WM_CHECK, AtomEnum::WINDOW).is_empty();
    }

    fn tell(&self, window: Window, kind: Atom, data: [u32; 5]) {
        let event = ClientMessageEvent::new(32, window, kind, data);
        let _ = self.conn.send_event(false, self.root, EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY, event);
    }

    fn pid_of(&self, window: Window) -> Option<i32> {
        let ask = res::ClientIdSpec { client: window, mask: res::ClientIdMask::LOCAL_CLIENT_PID };
        let told = self.conn.res_query_client_ids(&[ask]).ok().and_then(|c| c.reply().ok());
        // the X server knows it by itself; what a window says is only for programs it can't tell
        told.and_then(|r| r.ids.iter().find_map(|i| i.value.first().copied())).filter(|&p| p > 0)
            .or_else(|| self.words(window, self.atoms._NET_WM_PID, AtomEnum::CARDINAL).first().copied()).map(|p| p as i32)
    }

    fn place_of(&self, window: Window) -> Option<Rect> {
        let size = self.conn.get_geometry(window).ok()?.reply().ok()?;
        let at = self.conn.translate_coordinates(window, self.root, 0, 0).ok()?.reply().ok()?;
        Some(Rect { x: at.dst_x.into(), y: at.dst_y.into(), w: size.width.into(), h: size.height.into() })
    }

    fn active(&self) -> Option<Window> {
        if self.managed && !self.gamescope {
            return self.words(self.root, self.atoms._NET_ACTIVE_WINDOW, AtomEnum::WINDOW).first().copied();
        }
        let focus = self.conn.get_input_focus().ok()?.reply().ok()?.focus;
        // where nobody gives it to a window it follows the pointer, and the game is all there is
        if focus <= 1 { self.game.as_ref().map(|g| g.window) } else { Some(focus) }
    }

    /// The screen a place is on, and the part of it that windows may have.
    fn screen(&self, at: &Rect) -> (Rect, Rect) {
        let monitors = self.conn.randr_get_monitors(self.root, true).ok().and_then(|c| c.reply().ok()).map(|r| r.monitors).unwrap_or_default();
        let all: Vec<Rect> = monitors.iter().map(|m| Rect { x: m.x.into(), y: m.y.into(), w: m.width.into(), h: m.height.into() }).collect();
        let (x, y) = (at.x + at.w / 2, at.y + at.h / 2);
        let whole = all.iter().find(|r| r.holds(x, y)).or(all.first()).copied().unwrap_or_else(|| self.place_of(self.root).unwrap_or_default());
        let mut free = whole;
        if let [x, y, w, h, ..] = self.words(self.root, self.atoms._NET_WORKAREA, AtomEnum::CARDINAL)[..] {
            let (x, y, right, bottom) = (x as i32, y as i32, (x + w) as i32, (y + h) as i32);
            free.x = whole.x.max(x);
            free.y = whole.y.max(y);
            free.w = (whole.x + whole.w).min(right) - free.x;
            free.h = (whole.y + whole.h).min(bottom) - free.y;
            if free.w < 200 || free.h < 200 {
                free = whole;
            }
        }
        (whole, free)
    }

    // ---- the game's window

    /// Windows on the desktop that are the game's processes', and large enough for a game.
    fn windows(&self) -> Vec<Window> {
        let all = if self.managed && !self.gamescope {
            self.words(self.root, self.atoms._NET_CLIENT_LIST, AtomEnum::WINDOW)
        } else {
            self.conn.query_tree(self.root).ok().and_then(|c| c.reply().ok()).map(|t| t.children).unwrap_or_default()
        };
        let ours = self.canvas.as_ref().map(|c| c.window);
        all.into_iter().filter(|&w| Some(w) != ours).filter(|&w| self.pid_of(w).is_some_and(tree::has)).filter(|&w| {
            let about = self.conn.get_window_attributes(w).ok().and_then(|c| c.reply().ok());
            about.is_some_and(|a| a.class == WindowClass::INPUT_OUTPUT && (a.map_state == MapState::VIEWABLE || self.game.as_ref().is_some_and(|g| g.window == w && g.hidden)))
        }).collect()
    }

    fn find_game(&mut self) {
        let windows = self.windows();
        self.seen |= !windows.is_empty();
        let normal = |w: &Window| {
            let kinds = self.atoms_of(*w, self.atoms._NET_WM_WINDOW_TYPE);
            let large = self.place_of(*w).is_some_and(|p| p.w >= 200 && p.h >= 150);
            large && (kinds.is_empty() || kinds.contains(&self.atoms._NET_WM_WINDOW_TYPE_NORMAL)) && self.words(*w, AtomEnum::WM_TRANSIENT_FOR, AtomEnum::WINDOW).first().is_none_or(|&t| t <= 1 || t == self.root)
        };
        let good: Vec<Window> = windows.into_iter().filter(normal).collect();
        let now = self.game.as_ref().map(|g| g.window);
        let active = self.active();
        // the one in use, else the one there was, else the newest
        let best = good.iter().find(|&&w| Some(w) == active).or(good.iter().find(|&&w| Some(w) == now)).or(good.last()).copied();
        if best != now {
            self.leave_game();
            if let Some(window) = best {
                if let Err(e) = self.take_game(window) {
                    log(&format!("the game's window: {e}"));
                }
            }
        }
    }

    fn take_game(&mut self, window: Window) -> Result<(), Fail> {
        self.conn.change_window_attributes(window, &ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY | EventMask::PROPERTY_CHANGE))?;
        let place = self.place_of(window).ok_or("it is gone")?;
        self.game = Some(Game { window, place, full: false, hidden: false, resizable: false, dress: None, before: None, moved: 0 });
        self.read_state();
        self.read_size_limits();
        if let Some(full) = self.wanted.take() {
            if self.game.as_ref().is_some_and(|g| g.full != full) {
                self.set_state(full, self.atoms._NET_WM_STATE_FULLSCREEN, 0);
            }
        }
        self.undress()?;
        self.make_canvas()?;
        self.settle = soon(300);
        self.fit()?;
        log(&format!("the game's window is {}x{}{}", place.w, place.h, if self.game.as_ref().is_some_and(|g| g.full) { ", full screen" } else { "" }));
        Ok(())
    }

    /// Without the desktop's own title bar and border. Not in full screen, where there are none: some desktops put the
    /// window away for a moment to do it, and a game may take that badly.
    fn undress(&mut self) -> Result<(), Fail> {
        let Some(window) = self.game.as_ref().filter(|g| !g.full && g.dress.is_none()).map(|g| g.window) else { return Ok(()) };
        if self.overlay.has_bar() && self.managed {
            let dress = self.words(window, self.atoms._MOTIF_WM_HINTS, AtomEnum::ANY);
            // what may be done with it stays as it was
            let functions = dress.first().map_or(0, |f| f & 1);
            let bare = [functions | 2, dress.get(1).copied().unwrap_or(0), 0, 0, 0];
            self.conn.change_property32(PropMode::REPLACE, window, self.atoms._MOTIF_WM_HINTS, self.atoms._MOTIF_WM_HINTS, &bare)?;
            self.game.as_mut().unwrap().dress = Some(dress);
        }
        Ok(())
    }

    fn make_canvas(&mut self) -> Result<(), Fail> {
        if let Some(old) = self.canvas.take() {
            old.destroy(&self.conn);
        }
        let Some(game) = &self.game else { return Ok(()) };
        let free = self.puts_itself_away || !self.managed;
        let full = game.full;
        let mut canvas = Canvas::new(&self.conn, self.root, self.looks, free, full, self.solid)?;
        let (c, a, w) = (&self.conn, &self.atoms, canvas.window);
        let title = "Pogue";
        c.change_property8(PropMode::REPLACE, w, AtomEnum::WM_CLASS, AtomEnum::STRING, b"linux-pogue\0linux-pogue\0")?;
        c.change_property8(PropMode::REPLACE, w, a._NET_WM_NAME, a.UTF8_STRING, title.as_bytes())?;
        c.change_property32(PropMode::REPLACE, w, a._NET_WM_PID, AtomEnum::CARDINAL, &[std::process::id()])?;
        c.change_property32(PropMode::REPLACE, w, a._MOTIF_WM_HINTS, a._MOTIF_WM_HINTS, &[2, 0, 0, 0, 0])?;
        // GNOME lets a normal window grow into its place, which is nothing for a bar; KDE hides the other kind when it
        // isn't in front. GNOME makes only a normal one full screen
        let kind = if self.gnome && !full { a._NET_WM_WINDOW_TYPE_UTILITY } else { a._NET_WM_WINDOW_TYPE_NORMAL };
        c.change_property32(PropMode::REPLACE, w, a._NET_WM_WINDOW_TYPE, AtomEnum::ATOM, &[kind])?;
        let states = [a._NET_WM_STATE_SKIP_TASKBAR, a._NET_WM_STATE_SKIP_PAGER, a._NET_WM_STATE_FULLSCREEN];
        c.change_property32(PropMode::REPLACE, w, a._NET_WM_STATE, AtomEnum::ATOM, &states[..if full { 3 } else { 2 }])?;
        // above the game's window, put away and brought back with it
        c.change_property32(PropMode::REPLACE, w, AtomEnum::WM_TRANSIENT_FOR, AtomEnum::WINDOW, &[game.window])?;
        if self.gamescope {
            c.change_property32(PropMode::REPLACE, w, a.GAMESCOPE_EXTERNAL_OVERLAY, AtomEnum::CARDINAL, &[1])?;
        }
        if let Some(cursors) = &self.cursors {
            c.change_window_attributes(w, &ChangeWindowAttributesAux::new().cursor(cursors[0]))?;
        }
        if !free && !full {
            // Window managers push a window back that was wholly on the screen and no longer is, but the game's may hang
            // over the edge. One that never is wholly on the screen is left where it is put.
            canvas.below = self.place_of(self.root).map_or(0, |r| r.h);
        }
        self.canvas = Some(canvas);
        self.takes_focus(false)
    }

    /// Whether a click gives our window the keyboard.
    fn takes_focus(&self, yes: bool) -> Result<(), Fail> {
        if let Some(canvas) = &self.canvas {
            self.conn.change_property32(PropMode::REPLACE, canvas.window, AtomEnum::WM_HINTS, AtomEnum::WM_HINTS, &[1, u32::from(yes), 0, 0, 0, 0, 0, 0, 0])?;
        }
        Ok(())
    }

    fn leave_game(&mut self) {
        if let Some(game) = self.game.take() {
            if let Some(dress) = game.dress {
                let _ = match &dress[..] {
                    [] => self.conn.delete_property(game.window, self.atoms._MOTIF_WM_HINTS),
                    dress => self.conn.change_property32(PropMode::REPLACE, game.window, self.atoms._MOTIF_WM_HINTS, self.atoms._MOTIF_WM_HINTS, dress),
                };
            }
            if self.overlay.has_input() {
                self.overlay.close();
            }
        }
        if let Some(canvas) = self.canvas.take() {
            canvas.destroy(&self.conn);
        }
        self.let_go();
    }

    fn read_state(&mut self) {
        let Some(window) = self.game.as_ref().map(|g| g.window) else { return };
        let state = self.atoms_of(window, self.atoms._NET_WM_STATE);
        let has = |a: Atom| state.contains(&a);
        let iconic = self.words(window, self.atoms.WM_STATE, AtomEnum::ANY).first() == Some(&3);
        let place = self.place_of(window).unwrap_or_default();
        let (whole, _) = self.screen(&place);
        let full = self.gamescope || has(self.atoms._NET_WM_STATE_FULLSCREEN) || place.covers(&whole) || !self.managed && place.w >= whole.w && place.h >= whole.h;
        let hidden = iconic || has(self.atoms._NET_WM_STATE_HIDDEN);
        let maximised = has(self.atoms._NET_WM_STATE_MAXIMIZED_VERT) && !has(self.atoms._NET_WM_STATE_FULLSCREEN);
        let game = self.game.as_mut().unwrap();
        let newly_hidden = hidden && !game.hidden;
        if game.full != full {
            game.moved = 0;
            self.dirty = true;
        }
        (game.place, game.full, game.hidden) = (place, full, hidden);
        if newly_hidden && self.opened.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) && !self.puts_itself_away {
            // the menu took the focus, and the game went out of the way: from now on it keeps the focus
            log("the game puts itself away without the focus: it keeps it");
            self.puts_itself_away = true;
            self.activate(window);
            let _ = self.make_canvas();
            self.hold_until = soon(3000);
        }
        if maximised && self.overlay.has_bar() && !full {
            // the desktop's own way of it leaves no room for the bar
            self.set_state(false, self.atoms._NET_WM_STATE_MAXIMIZED_VERT, self.atoms._NET_WM_STATE_MAXIMIZED_HORZ);
            self.fill_screen();
        }
    }

    fn read_size_limits(&mut self) {
        let Some(window) = self.game.as_ref().map(|g| g.window) else { return };
        let hints = self.words(window, AtomEnum::WM_NORMAL_HINTS, AtomEnum::WM_SIZE_HINTS);
        let fixed = hints.len() >= 9 && hints[0] & 0x30 == 0x30 && hints[5] == hints[7] && hints[6] == hints[8];
        self.game.as_mut().unwrap().resizable = !fixed;
    }

    fn set_state(&self, on: bool, state: Atom, also: Atom) {
        if let Some(game) = &self.game {
            self.tell(game.window, self.atoms._NET_WM_STATE, [u32::from(on), state, also, 2, 0]);
        }
    }

    fn move_game(&mut self, to: Rect) {
        if let Some(game) = &self.game {
            let aux = ConfigureWindowAux::new().x(to.x).y(to.y).width(to.w.max(1) as u32).height(to.h.max(1) as u32);
            let _ = self.conn.configure_window(game.window, &aux);
        }
    }

    fn fill_screen(&mut self) {
        let bar = self.overlay.bar_height();
        let Some(place) = self.game.as_ref().map(|g| g.place) else { return };
        let (_, free) = self.screen(&place);
        let game = self.game.as_mut().unwrap();
        if game.before.is_none() {
            let (w, h) = (free.w * 3 / 4, (free.h - bar) * 3 / 4);
            game.before = Some(Rect { x: free.x + (free.w - w) / 2, y: free.y + bar + (free.h - bar - h) / 2, w, h });
        }
        self.move_game(Rect { y: free.y + bar, h: free.h - bar, ..free });
        self.settle = soon(300);
    }

    /// A window whose bar would be above the screen is moved down, and made lower where it then wouldn't fit.
    fn make_room(&mut self) {
        let bar = self.overlay.bar_height();
        let Some(game) = self.game.as_mut().filter(|g| !g.full && !g.hidden && g.moved < 4) else { return };
        let (place, resizable) = (game.place, game.resizable);
        let (_, free) = self.screen(&place);
        let mut to = place;
        if to.y - bar < free.y {
            to.y = free.y + bar;
            let over = to.y + to.h - (free.y + free.h);
            if over > 0 && resizable && to.h - over > 200 {
                to.h -= over;
            }
        }
        if to != place {
            self.game.as_mut().unwrap().moved += 1;
            self.move_game(to);
        }
    }

    /// Our window where the game's is, and as much of it as there is something to see.
    fn fit(&mut self) -> Result<(), Fail> {
        if self.canvas.as_ref().is_some_and(|c| self.game.as_ref().is_some_and(|g| c.full != g.full)) {
            self.undress()?;
            // window managers keep a window out of their panels' way unless it is full screen from the start
            self.make_canvas()?;
            if self.overlay.has_input() {
                self.focus_again()?;
            }
        }
        let Some(game) = &self.game else { return Ok(()) };
        let (place, full, hidden, resizable) = (game.place, game.full, game.hidden, game.resizable);
        self.overlay.set_window_state(full, game.before.is_some(), self.focus);
        // once, with the right size: the menu is laid out and drawn anew for each other one
        let above = if full { 0 } else { self.overlay.bar_height() };
        self.overlay.set_size(place.w, place.h + above, self.scale);
        let bar = self.overlay.bar_height();
        let menu = self.overlay.has_input() || self.closing.is_some_and(|t| t > Instant::now());
        let edge = if full || !resizable || bar == 0 || self.solid || !self.managed { 0 } else { (EDGE * self.scale) as i32 };
        let slid = full && !menu && self.overlay.spot(1.0, 0.0) != Spot::Picture;
        let canvas = self.canvas.as_mut().ok_or("no window")?;
        let (w, h) = (place.w, place.h + above);
        let show = !hidden && (menu || slid || !full && bar > 0);
        if show {
            let (at, parts) = if slid {
                (place, vec![[0, 0, w, bar]])
            } else {
                let mut parts = vec![[edge, 0, w, if menu { h } else { above }]];
                if edge > 0 {
                    parts.extend([[0, 0, edge, h + edge], [edge + w, 0, edge, h + edge], [edge, h, w, edge]]);
                }
                (Rect { x: place.x - edge, y: place.y - above, w: w + 2 * edge, h: h + edge }, parts)
            };
            if canvas.place != at {
                self.dirty = true;
            }
            canvas.put(&self.conn, at)?;
            canvas.shape(&self.conn, parts)?;
            canvas.only_top(if menu { None } else { Some(bar) });
            self.dirty |= !canvas.shown;
        }
        canvas.show(&self.conn, show)?;
        if show && std::mem::take(&mut self.focus_when_shown) {
            self.focus_again()?;
        }
        Ok(())
    }

    fn edge(&self) -> i32 {
        match (&self.canvas, &self.game) {
            (Some(c), Some(g)) => g.place.x - c.place.x,
            _ => 0,
        }
    }

    // ---- the focus and the input

    fn activate(&self, window: Window) {
        if self.managed {
            self.tell(window, self.atoms._NET_ACTIVE_WINDOW, [2, self.time, 0, 0, 0]);
        } else {
            let _ = self.conn.set_input_focus(InputFocus::PARENT, window, x11rb::CURRENT_TIME);
        }
    }

    /// The menu is open: keyboard and mouse are its own. With the focus the game knows that it hasn't it, and most then
    /// leave controllers alone too; if it can't be without the focus, the X server gives both to our window anyway.
    fn take_input(&mut self) -> Result<(), Fail> {
        self.opened = Some(Instant::now());
        self.fit()?;
        self.focus_again()
    }

    fn focus_again(&mut self) -> Result<(), Fail> {
        if self.puts_itself_away {
            self.hold_until = soon(3000);
            return Ok(());
        }
        self.takes_focus(true)?;
        self.focus_by = soon(500);
        match self.canvas.as_ref().filter(|c| c.shown).map(|c| c.window) {
            Some(window) => {
                self.conn.sync()?;
                self.activate(window);
            }
            None => self.focus_when_shown = true,
        }
        Ok(())
    }

    fn hold(&mut self) {
        let Some(canvas) = self.canvas.as_ref().filter(|c| c.shown) else { return };
        let mouse = EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION;
        let mouse = self.conn.grab_pointer(false, canvas.window, mouse, GrabMode::ASYNC, GrabMode::ASYNC, x11rb::NONE, x11rb::NONE, x11rb::CURRENT_TIME);
        let mouse = mouse.ok().and_then(|c| c.reply().ok()).is_some_and(|r| r.status == GrabStatus::SUCCESS);
        let keys = self.conn.grab_keyboard(false, canvas.window, x11rb::CURRENT_TIME, GrabMode::ASYNC, GrabMode::ASYNC);
        let keys = keys.ok().and_then(|c| c.reply().ok()).is_some_and(|r| r.status == GrabStatus::SUCCESS);
        self.holding = true;
        if mouse && keys {
            self.hold_until = None;
        } else if due(&mut self.hold_until) {
            log(&format!("the game holds the {} and doesn't let go", if mouse { "keyboard" } else if keys { "mouse" } else { "keyboard and mouse" }));
        }
    }

    fn let_go(&mut self) {
        (self.hold_until, self.focus_by) = (None, None);
        if std::mem::take(&mut self.holding) {
            let _ = self.conn.ungrab_pointer(x11rb::CURRENT_TIME);
            let _ = self.conn.ungrab_keyboard(x11rb::CURRENT_TIME);
        }
    }

    fn give_input_back(&mut self) -> Result<(), Fail> {
        self.opened = None;
        self.closing = soon(pogue_overlay::menu::SLIDE_OUT + 20);
        self.let_go();
        self.takes_focus(false)?;
        if let Some(game) = &self.game {
            // keys and buttons that are down now come up in the game's window: the overlay forgets them
            self.overlay.set_window_state(game.full, game.before.is_some(), false);
            self.overlay.set_window_state(game.full, game.before.is_some(), self.focus);
            if self.focus && !game.hidden {
                self.activate(game.window);
            }
        }
        Ok(())
    }

    /// The pointer over a window that isn't ours: for the bar in full screen, which comes when it is at the top.
    fn watch_pointer(&mut self) {
        // less often while it stands still, as when a controller is played with
        let still = self.pointer_went.elapsed() > Duration::from_secs(5);
        self.look_at_pointer = Instant::now() + Duration::from_millis(if still { 250 } else { 100 });
        let Some(game) = self.game.as_ref().filter(|g| g.full && !g.hidden && self.focus) else { return };
        if self.overlay.has_input() || !self.overlay.has_bar() || !self.keyboard {
            return;
        }
        let Some(at) = self.conn.query_pointer(self.root).ok().and_then(|c| c.reply().ok()) else { return };
        let now = (i32::from(at.root_x) - game.place.x, i32::from(at.root_y) - game.place.y);
        let pressed = u16::from(at.mask) & 0x1f00 != 0;
        if now != self.pointer && !pressed && (0..game.place.w).contains(&now.0) && (0..game.place.h).contains(&now.1) {
            self.overlay.pointer_moved(now.0 as f32, now.1 as f32);
        }
        if now != self.pointer {
            self.pointer = now;
            self.pointer_went = Instant::now();
        }
    }

    fn pads(&mut self, pads: &mut Pads) {
        let mut changed = pads.listen(self.overlay.has_input());
        let (more, gone, elsewhere) = pads.read();
        changed.extend(more.into_iter().filter(|m| !changed.contains(m)).collect::<Vec<_>>());
        for number in gone {
            self.overlay.pad_removed(number);
        }
        for number in elsewhere {
            self.overlay.pad_elsewhere(number);
        }
        for number in changed {
            let for_menu = pads.for_menu(number);
            // a controller works the menu of the game that is in front, and one that the game was given its menu wherever it is
            if !self.focus && !pads.given && !self.overlay.has_input() || !pads.counts(number) {
                continue;
            }
            let Some(pad) = pads.all.iter().find(|p| p.number == number) else { continue };
            let (buttons, x, y) = pad.state();
            if buttons != 0 {
                self.overlay.set_pad_style(pad.style);
            }
            self.overlay.pad(number, buttons, x, y);
            if for_menu {
                if self.overlay.has_input() { self.overlay.close() } else { self.overlay.open() }
            }
            // while it is the game that is played, nothing of ours changes
            self.dirty |= self.overlay.has_input();
        }
    }

    /// Which way an edge is pulled there: _NET_WM_MOVERESIZE's numbers.
    fn pull(&self, x: i32, y: i32) -> Option<u32> {
        let edge = self.edge();
        let canvas = self.canvas.as_ref().filter(|_| edge > 0)?;
        let (w, h, corner) = (canvas.place.w, canvas.place.h, edge * 3);
        let (left, right, bottom) = (x < edge, x >= w - edge, y >= h - edge);
        let top = y < edge / 2 && !self.overlay.has_input();
        Some(match () {
            _ if (left || top) && x < corner && y < corner => 0,
            _ if (right || top) && x >= w - corner && y < corner => 2,
            _ if top => 1,
            _ if (right || bottom) && x >= w - corner && y >= h - corner => 4,
            _ if (left || bottom) && x < corner && y >= h - corner => 6,
            _ if right => 3,
            _ if bottom => 5,
            _ if left => 7,
            _ => return None,
        })
    }

    fn pointer(&mut self, x: i16, y: i16, root: (i16, i16), button: Option<(u8, bool)>) {
        self.dirty = true;
        let Some(canvas) = &self.canvas else { return };
        let window = canvas.window;
        let at = ((i32::from(x) - self.edge()) as f32, f32::from(y));
        let (full, before) = self.game.as_ref().map_or((true, false), |g| (g.full, g.before.is_some()));
        let pull = self.pull(x.into(), y.into()).filter(|_| !full && !before);
        match button {
            None => {
                if let Some((sx, sy, direction)) = self.drag {
                    let far = (root.0 - sx).abs().max((root.1 - sy).abs());
                    if far > 3 || direction != 8 {
                        self.drag = None;
                        self.desktop_moves(sx, sy, direction);
                    }
                    return;
                }
                if let Some(cursors) = &self.cursors {
                    let which = match pull { Some(3 | 7) => 1, Some(1 | 5) => 2, Some(0 | 4) => 3, Some(2 | 6) => 4, _ => 0 };
                    let _ = self.conn.change_window_attributes(window, &ChangeWindowAttributesAux::new().cursor(cursors[which]));
                }
                self.overlay.pointer_moved(at.0, at.1);
            }
            Some((1, true)) if pull.is_some() => self.drag = Some((root.0, root.1, pull.unwrap())),
            // the desktop moves the window; two presses are the overlay's to notice
            Some((1, true)) if !full && self.overlay.spot(at.0, at.1) == Spot::Title => {
                self.drag = Some((root.0, root.1, 8));
                self.overlay.title_pressed(at.0, at.1);
            }
            Some((1, false)) if self.drag.take().is_some() => {}
            Some((4 | 5, down)) => {
                if down {
                    self.overlay.wheel(if button == Some((4, true)) { 1.0 } else { -1.0 });
                }
            }
            Some((n @ 1..=3, down)) => {
                self.overlay.pointer_button(n.into(), down, at.0, at.1);
            }
            Some(_) => {}
        }
    }

    fn desktop_moves(&mut self, x: i16, y: i16, direction: u32) {
        let Some(game) = &mut self.game else { return };
        if direction == 8 && game.before.is_some() {
            // out of the size of the screen it is held where it was along the title
            let (before, place) = (game.before.take().unwrap(), game.place);
            let along = (i32::from(x) - place.x) * before.w / place.w.max(1);
            self.move_game(Rect { x: i32::from(x) - along, y: place.y, ..before });
        }
        let window = self.game.as_ref().unwrap().window;
        let _ = self.conn.ungrab_pointer(x11rb::CURRENT_TIME);
        self.tell(window, self.atoms._NET_WM_MOVERESIZE, [x as i32 as u32, y as i32 as u32, direction, 1, 2]);
        self.overlay.pointer_left();
    }

    fn key(&mut self, code: u8, down: bool, state: u16, time: u32) {
        let last = if down { self.down.insert(code, time) } else { self.down.remove(&code) };
        let repeat = down && last.is_some_and(|t| time.wrapping_sub(t) < 1500);
        self.raw_escape = None;
        self.dirty = true;
        if !self.keyboard {
            return;
        }
        if code == ESCAPE && down && state & 1 != 0 {
            if self.game.is_none() || !self.overlay.has_input() && !self.focus {
                return;
            }
            if repeat {
                return;
            }
            // Shift went down before our window saw anything, and what closed the menu came up in the game's
            self.overlay.key(key::ESCAPE, false, false);
            self.overlay.key(key::LEFT_SHIFT, true, false);
            self.overlay.key(key::ESCAPE, true, false);
            self.overlay.key(key::LEFT_SHIFT, false, false);
            return;
        }
        if down && !repeat {
            // it may have come up where we didn't see it, as when it opened the menu
            self.overlay.key(usb(code), false, false);
        }
        self.overlay.key(usb(code), down, repeat);
    }

    /// XWayland may not tell of a key that comes up while the focus goes from one window to another. The next press would
    /// be taken for that key still being held.
    fn forget_keys(&mut self) {
        if self.down.is_empty() && !self.raw_shift {
            return;
        }
        let Some(now) = self.conn.query_keymap().ok().and_then(|c| c.reply().ok()).map(|r| r.keys) else { return };
        let is_down = |code: u8| now[usize::from(code / 8)] & 1 << (code % 8) != 0;
        self.down.retain(|&code, _| is_down(code));
        self.raw_shift &= is_down(50) || is_down(62);
    }

    // ---- events

    fn event(&mut self, event: Event, pads: &mut Pads) -> Result<(), Fail> {
        let is_game = |w: Window| self.game.as_ref().is_some_and(|g| g.window == w);
        let is_ours = |w: Window| self.canvas.as_ref().is_some_and(|c| c.window == w);
        match event {
            Event::PropertyNotify(e) if e.window == self.root => {
                if e.atom == self.atoms._NET_CLIENT_LIST {
                    self.look_for_windows = Some(Instant::now());
                } else if e.atom == self.atoms._NET_ACTIVE_WINDOW {
                    self.time = e.time;
                    self.look_at_keys = soon(100);
                    self.look_at_focus(pads);
                    // another window of the game's may be the one in use now
                    if !self.focus {
                        self.look_for_windows = Some(Instant::now());
                    }
                } else if e.atom == self.atoms._NET_SUPPORTING_WM_CHECK {
                    self.look_for_manager();
                }
            }
            Event::PropertyNotify(e) if is_game(e.window) => {
                if e.atom == self.atoms._NET_WM_STATE || e.atom == self.atoms.WM_STATE {
                    self.read_state();
                    self.fit()?;
                } else if e.atom == u32::from(AtomEnum::WM_NORMAL_HINTS) {
                    self.read_size_limits();
                    self.fit()?;
                }
            }
            Event::MapNotify(e) if e.event == self.root && !is_ours(e.window) => self.look_for_windows = Some(Instant::now()),
            Event::UnmapNotify(e) if is_game(e.window) => self.look_for_windows = soon(50),
            Event::DestroyNotify(e) if is_game(e.window) => {
                self.leave_game();
                self.look_for_windows = Some(Instant::now());
            }
            Event::ConfigureNotify(e) if is_game(e.window) => {
                let before = self.game.as_ref().unwrap().place;
                self.read_state();
                if let Some(game) = &mut self.game {
                    if (game.place.w, game.place.h) != (before.w, before.h) {
                        self.dirty = true;
                    }
                }
                self.settle = soon(250);
                self.fit()?;
            }
            Event::ConfigureNotify(e) if is_ours(e.window) => {
                if let Some(at) = self.place_of(e.window) {
                    let canvas = self.canvas.as_mut().unwrap();
                    if (at.x, at.y, at.w) != (canvas.place.x, canvas.place.y, canvas.place.w) && !canvas.free && canvas.shown && canvas.again < 5 {
                        canvas.again += 1;
                        canvas.put_again(&self.conn)?;
                    }
                }
            }
            Event::ReparentNotify(e) if is_game(e.window) => {
                self.read_state();
                self.fit()?;
            }
            Event::Expose(e) if is_ours(e.window) => {
                self.dirty = true;
                self.canvas.as_mut().unwrap().whole = true;
            }
            Event::FocusIn(e) if is_ours(e.event) => {
                self.focus_by = None;
                self.look_at_keys = soon(100);
            }
            Event::FocusIn(_) | Event::FocusOut(_) => self.look_at_focus(pads),
            Event::KeyPress(e) => {
                self.time = e.time;
                self.key(e.detail, true, e.state.into(), e.time);
            }
            Event::KeyRelease(e) => self.key(e.detail, false, e.state.into(), e.time),
            Event::ButtonPress(e) if is_ours(e.event) => {
                self.time = e.time;
                self.pointer(e.event_x, e.event_y, (e.root_x, e.root_y), Some((e.detail, true)));
            }
            Event::ButtonRelease(e) if is_ours(e.event) => self.pointer(e.event_x, e.event_y, (e.root_x, e.root_y), Some((e.detail, false))),
            Event::MotionNotify(e) if is_ours(e.event) => self.pointer(e.event_x, e.event_y, (e.root_x, e.root_y), None),
            Event::LeaveNotify(e) if is_ours(e.event) && e.mode == NotifyMode::NORMAL => {
                self.overlay.pointer_left();
                self.dirty = true;
            }
            Event::XinputRawKeyPress(e) => match e.detail {
                50 | 62 => self.raw_shift = true,
                9 if self.raw_shift && self.focus && !self.overlay.has_input() => self.raw_escape = soon(40),
                _ => {}
            },
            Event::XinputRawKeyRelease(e) => {
                // wherever the focus is: the key that opened the menu can come up in the game's window
                self.down.remove(&(e.detail as u8));
                self.raw_shift &= !matches!(e.detail, 50 | 62);
            }
            Event::ClientMessage(e) if e.type_ == self.atoms.WM_PROTOCOLS && e.data.as_data32()[0] == self.atoms._NET_WM_PING => self.ponged = true,
            Event::RandrScreenChangeNotify(_) => self.settle = soon(300),
            _ => {}
        }
        Ok(())
    }

    fn look_at_focus(&mut self, pads: &mut Pads) {
        let active = self.active();
        let game = self.game.as_ref().map(|g| g.window);
        let canvas = self.canvas.as_ref().map(|c| c.window);
        let focus = active.is_some() && (active == game || active == canvas) || self.gamescope && game.is_some() || self.holding;
        if focus != self.focus {
            self.focus = focus;
            pads.front(focus);
            if let Some(game) = &self.game {
                self.overlay.set_window_state(game.full, game.before.is_some(), focus);
                self.dirty = true;
            }
            if focus && self.overlay.has_input() && !self.puts_itself_away {
                // back to an open menu
                if let Some(canvas) = canvas.filter(|_| active == game) {
                    self.activate(canvas);
                }
            }
            if focus {
                // what was held meanwhile isn't news
                for pad in &pads.all {
                    if pads.counts(pad.number) && pad.state().0 == 0 {
                        self.overlay.pad(pad.number, 0, 0, 0);
                    }
                }
            }
        }
    }

    fn tick(&mut self) {
        self.overlay.tick(self.started.elapsed().as_millis() as u64);
    }

    /// Everything there is to do now; when the next is.
    pub fn work(&mut self, pads: &mut Pads) -> Result<Option<Instant>, Fail> {
        // before it hears of keys and controllers: it may have slept for long, and would take what comes now for that old
        self.tick();
        while let Some(event) = match self.early.take() { Some(event) => Some(event), None => self.conn.poll_for_event()? } {
            self.event(event, pads)?;
        }
        if due(&mut self.look_for_windows) {
            self.find_game();
            self.look_at_focus(pads);
            // without a window manager nobody tells of everything, and a game's first window may be a moment's
            self.look_for_windows = soon(if self.game.is_none() { 250 } else if self.managed && !self.gamescope && self.focus { 10_000 } else { 2000 });
        }
        if due(&mut self.look_at_keys) {
            self.forget_keys();
        }
        if due(&mut self.raw_escape) && !self.overlay.has_input() {
            self.overlay.open();
        }
        if due(&mut self.settle) {
            let held = self.conn.query_pointer(self.root)?.reply().is_ok_and(|p| u16::from(p.mask) & 0x700 != 0);
            if held {
                self.settle = soon(250);
            } else if self.overlay.has_bar() {
                self.make_room();
            }
        }
        self.pads(pads);
        if self.look_at_pointer <= Instant::now() {
            self.watch_pointer();
        }
        self.tick();
        self.actions()?;
        let waiting = pads.keep(self.overlay.has_input() && self.game.is_some());
        if self.overlay.has_input() && self.game.is_some() {
            if due(&mut self.focus_by) {
                self.hold_until = soon(2000);
            }
            if self.hold_until.is_some() {
                self.hold();
            }
        }
        let over = due(&mut self.closing);
        self.fit()?;
        self.dirty |= over || due(&mut self.changes);
        // one that is still to come isn't put off, or a stick that moves all the time would hold up what slides
        let next = self.overlay.next_change().map(|ms| Instant::now() + Duration::from_millis(ms.max(15)));
        self.changes = self.changes.into_iter().chain(next).min();
        let (edge, mut later) = (self.edge(), None);
        if let Some(canvas) = self.canvas.as_mut().filter(|c| c.shown && self.dirty) {
            // a mouse may tell of itself a thousand times a second
            let next = self.drawn + Duration::from_millis(7);
            if next > Instant::now() {
                later = Some(next);
            } else {
                self.dirty = false;
                self.drawn = Instant::now();
                canvas.draw(&self.conn, &mut self.overlay, edge)?;
            }
        }
        self.conn.flush()?;
        // what came with an answer of the X server's has been read already, so waiting for more to read would miss it
        self.early = self.conn.poll_for_event()?;
        if self.early.is_some() {
            return Ok(Some(Instant::now()));
        }
        let mut until: Vec<Instant> = [self.look_for_windows, self.look_at_keys, self.raw_escape, self.settle, self.focus_by, self.closing, self.changes, later, pads.next()].into_iter().flatten().collect();
        if self.hold_until.is_some() || waiting {
            until.push(Instant::now() + Duration::from_millis(30));
        }
        if self.game.as_ref().is_some_and(|g| g.full && !g.hidden) && self.focus && self.keyboard && self.overlay.has_bar() && !self.overlay.has_input() {
            until.push(self.look_at_pointer);
        }
        Ok(until.into_iter().min())
    }

    fn actions(&mut self) -> Result<(), Fail> {
        while let Some(action) = self.overlay.next_action() {
            self.dirty = true;
            match action {
                Action::MenuOpened => self.take_input()?,
                Action::MenuClosed => self.give_input_back()?,
                Action::SetPaused(paused) => self.wishes.push(Wish::Pause(paused)),
                Action::PauseSetting(pause) => self.wishes.push(Wish::PauseSetting(pause)),
                Action::Screenshot => self.wishes.push(Wish::Screenshot),
                Action::Quit(_) => self.wishes.push(Wish::Quit),
                Action::Minimise => {
                    if let Some(game) = &self.game {
                        self.tell(game.window, self.atoms.WM_CHANGE_STATE, [3, 0, 0, 0, 0]);
                    }
                }
                Action::SetFullScreen(on) => self.set_state(on, self.atoms._NET_WM_STATE_FULLSCREEN, 0),
                Action::LeaveFullScreenByDrag { .. } => self.set_state(false, self.atoms._NET_WM_STATE_FULLSCREEN, 0),
                Action::Restore => {
                    if let Some(before) = self.game.as_mut().and_then(|g| g.before.take()) {
                        self.move_game(before);
                    }
                }
                Action::SaveState(_) | Action::LoadState(_) | Action::SetVolume(_) | Action::HostItem(..) => {}
            }
        }
        Ok(())
    }

    // ---- for the program

    /// Ask the game's windows to close, as a title bar's button does. Whether one can be asked.
    pub fn ask_to_close(&mut self) -> bool {
        let windows: Vec<(Window, Vec<u32>)> = self.windows().into_iter().map(|w| (w, self.atoms_of(w, self.atoms.WM_PROTOCOLS)))
            .filter(|(_, protocols)| protocols.contains(&self.atoms.WM_DELETE_WINDOW)).collect();
        let answers = windows.iter().any(|(_, protocols)| protocols.contains(&self.atoms._NET_WM_PING));
        self.unread = (!answers).then(|| Unread::before(windows.iter().filter_map(|(w, _)| self.pid_of(*w)).collect::<HashSet<_>>()));
        for (window, protocols) in &windows {
            let event = |what: Atom| ClientMessageEvent::new(32, *window, self.atoms.WM_PROTOCOLS, [what, self.time, *window, 0, 0]);
            let _ = self.conn.send_event(false, *window, EventMask::NO_EVENT, event(self.atoms.WM_DELETE_WINDOW));
            if protocols.contains(&self.atoms._NET_WM_PING) {
                self.ponged = false;
                let _ = self.conn.send_event(false, *window, EventMask::NO_EVENT, event(self.atoms._NET_WM_PING));
            }
        }
        let _ = self.conn.flush();
        !windows.is_empty()
    }

    /// Whether the game has given a sign of life since it was asked to close, as far as that can be told. To be asked again and again.
    pub fn answers(&mut self) -> bool {
        self.ponged && !self.unread.as_mut().is_some_and(Unread::none_read)
    }

    pub fn screenshot(&mut self, path: &Path) -> Result<(), Fail> {
        let window = self.game.as_ref().ok_or("no window")?.window;
        // where windows aren't mixed, ours is in the picture of the one below
        let hide = self.canvas.as_ref().filter(|c| self.solid && c.shown).map(|c| c.window);
        if let Some(canvas) = hide {
            self.conn.unmap_window(canvas)?;
            self.conn.sync()?;
            std::thread::sleep(Duration::from_millis(100));
        }
        let done = picture(&self.conn, window, path);
        if let Some(canvas) = hide {
            self.conn.map_window(canvas)?;
            self.dirty = true;
            if self.overlay.has_input() {
                // what was held for it is let go when it isn't shown
                self.hold_until = soon(2000);
            }
        }
        done
    }
}

impl Drop for Desk {
    fn drop(&mut self) {
        self.leave_game();
        let _ = self.conn.sync();
    }
}

trait Render {
    fn render_version(&self) -> Result<(), Fail>;
}

impl Render for RustConnection {
    fn render_version(&self) -> Result<(), Fail> {
        use x11rb::protocol::{render, shape};
        for name in [render::X11_EXTENSION_NAME, shape::X11_EXTENSION_NAME] {
            self.extension_information(name)?.ok_or("an extension of the X server is missing")?;
        }
        render::ConnectionExt::render_query_version(self, 0, 11)?.reply()?;
        Ok(())
    }
}

/// The USB number of a key, for those the menu knows; others get one that is nothing there.
fn usb(code: u8) -> u32 {
    match code {
        38 => key::A,
        40 => key::D,
        24 => key::Q,
        27 => key::R,
        39 => key::S,
        25 => key::W,
        36 => key::ENTER,
        ESCAPE => key::ESCAPE,
        22 => key::BACKSPACE,
        23 => key::TAB,
        65 => key::SPACE,
        114 => key::RIGHT,
        113 => key::LEFT,
        116 => key::DOWN,
        111 => key::UP,
        104 => key::KEYPAD_ENTER,
        50 => key::LEFT_SHIFT,
        62 => key::RIGHT_SHIFT,
        code => 1000 + u32::from(code),
    }
}
