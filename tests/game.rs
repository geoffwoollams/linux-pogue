//! A game of our own for the tests: a window that writes down, one line each, what reaches it.
//! `game press KEY...` presses keys instead: numbers, 50+9 for two at once, 9x500 to hold one for 500 ms, w100 to wait 100 ms, b400,300 to click there, m400,300 to only go there.
//! `game LOG [full] [stubborn] [away] [grab] [fixed] [starts] [hangs] [wayland] [bad] [nofuse]`
use std::io::Write;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::*;
use x11rb::protocol::Event;
use x11rb::wrapper::ConnectionExt as _;

x11rb::atom_manager! {
    Atoms: AtomsCookie { WM_PROTOCOLS, WM_DELETE_WINDOW, WM_CHANGE_STATE, _NET_WM_STATE, _NET_WM_STATE_FULLSCREEN, _NET_WM_NAME, UTF8_STRING,
    }
}

fn press(what: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    use x11rb::protocol::xtest::ConnectionExt as _;
    let (conn, screen) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen].root;
    let pause = |ms| std::thread::sleep(std::time::Duration::from_millis(ms));
    let send = |kind: u8, detail: u8, x: i16, y: i16| -> Result<(), Box<dyn std::error::Error>> {
        conn.xtest_fake_input(kind, detail, 0, root, x, y, 0)?.check()?;
        Ok(())
    };
    for each in what {
        if let Some(ms) = each.strip_prefix('w') {
            pause(ms.parse()?);
        } else if let Some((x, y)) = each.strip_prefix('m').and_then(|m| m.split_once(',')) {
            send(MOTION_NOTIFY_EVENT, 0, x.parse()?, y.parse()?)?;
        } else if let Some((x, y)) = each.strip_prefix('b').and_then(|b| b.split_once(',')) {
            send(MOTION_NOTIFY_EVENT, 0, x.parse()?, y.parse()?)?;
            pause(30);
            send(BUTTON_PRESS_EVENT, 1, 0, 0)?;
            send(BUTTON_RELEASE_EVENT, 1, 0, 0)?;
        } else {
            let (keys, held) = each.split_once('x').unwrap_or((each, "0"));
            let keys = keys.split('+').map(str::parse).collect::<Result<Vec<u8>, _>>()?;
            for &key in &keys {
                send(KEY_PRESS_EVENT, key, 0, 0)?;
            }
            pause(held.parse()?);
            for &key in keys.iter().rev() {
                send(KEY_RELEASE_EVENT, key, 0, 0)?;
            }
        }
        pause(60);
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args[0] == "press" {
        return press(&args[1..]);
    }
    let has = |what: &str| args[1..].iter().any(|a| a == what);
    let mut log = std::fs::File::options().create(true).append(true).open(&args[0])?;
    let mut say = move |line: String| writeln!(log, "{line}").unwrap();
    if has("starts") {
        // a launcher that is gone once the game runs
        let rest: Vec<&String> = args.iter().filter(|a| *a != "starts").collect();
        std::process::Command::new(std::env::current_exe()?).args(rest).spawn()?;
        return Ok(());
    }
    say(format!("start in {}", std::env::current_dir()?.display()));
    for name in ["TEST_VALUE", "SDL_VIDEODRIVER", "WAYLAND_DISPLAY", "HOME"] {
        say(format!("{name}={}", std::env::var(name).unwrap_or_default()));
    }
    if has("bad") {
        println!("it says something");
        std::process::exit(3);
    }
    if has("nofuse") && std::env::var_os("APPDIR").is_none() {
        eprintln!("fuse: mount failed: Operation not permitted\nCannot mount AppImage, please check your FUSE setup.");
        std::process::exit(127);
    }
    if has("wayland") && std::env::var("SDL_VIDEODRIVER").is_ok_and(|v| v == "x11") {
        say("only Wayland".into());
        std::process::exit(1);
    }
    let (conn, screen) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen].clone();
    let atoms = Atoms::new(&conn)?.reply()?;
    let window = conn.generate_id()?;
    let events = EventMask::KEY_PRESS | EventMask::BUTTON_PRESS | EventMask::POINTER_MOTION | EventMask::FOCUS_CHANGE | EventMask::STRUCTURE_NOTIFY | EventMask::EXPOSURE;
    let (w, h) = if has("full") { (root.width_in_pixels, root.height_in_pixels) } else { (800, 600) };
    conn.create_window(root.root_depth, window, root.root, 100, 100, w, h, 0, WindowClass::INPUT_OUTPUT, 0,
        &CreateWindowAux::new().background_pixel(0x2060a0).event_mask(events))?;
    conn.change_property32(PropMode::REPLACE, window, atoms.WM_PROTOCOLS, AtomEnum::ATOM, &[atoms.WM_DELETE_WINDOW])?;
    conn.change_property8(PropMode::REPLACE, window, atoms._NET_WM_NAME, atoms.UTF8_STRING, b"Stand-in")?;
    if has("full") {
        conn.change_property32(PropMode::REPLACE, window, atoms._NET_WM_STATE, AtomEnum::ATOM, &[atoms._NET_WM_STATE_FULLSCREEN])?;
    }
    if has("fixed") {
        let (w, h) = (u32::from(w), u32::from(h));
        conn.change_property32(PropMode::REPLACE, window, AtomEnum::WM_NORMAL_HINTS, AtomEnum::WM_SIZE_HINTS,
            &[0x30, 0, 0, 0, 0, w, h, w, h, 0, 0, 0, 0, 0, 0, 0, 0, 0])?;
    }
    conn.map_window(window)?;
    conn.flush()?;
    loop {
        match conn.wait_for_event()? {
            Event::KeyPress(e) => say(format!("key {}", e.detail)),
            Event::ButtonPress(e) => say(format!("button {} at {} {}", e.detail, e.event_x, e.event_y)),
            Event::MotionNotify(e) => say(format!("motion {} {}", e.event_x, e.event_y)),
            Event::FocusIn(e) if e.mode == NotifyMode::NORMAL || e.mode == NotifyMode::WHILE_GRABBED => {
                say("focus".into());
                if has("grab") {
                    let keys = conn.grab_keyboard(false, window, x11rb::CURRENT_TIME, GrabMode::ASYNC, GrabMode::ASYNC)?.reply()?.status;
                    conn.grab_pointer(true, window, EventMask::BUTTON_PRESS | EventMask::POINTER_MOTION, GrabMode::ASYNC, GrabMode::ASYNC, window, x11rb::NONE, x11rb::CURRENT_TIME)?.reply()?;
                    say(format!("grab {}", keys == GrabStatus::SUCCESS));
                }
            }
            Event::FocusOut(e) if e.mode == NotifyMode::NORMAL || e.mode == NotifyMode::WHILE_GRABBED => {
                say("no focus".into());
                if has("grab") {
                    conn.ungrab_keyboard(x11rb::CURRENT_TIME)?;
                    conn.ungrab_pointer(x11rb::CURRENT_TIME)?;
                }
                if has("away") {
                    let event = ClientMessageEvent::new(32, window, atoms.WM_CHANGE_STATE, [3, 0, 0, 0, 0]);
                    conn.send_event(false, root.root, EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY, event)?;
                }
            }
            Event::MapNotify(_) => {
                say("shown".into());
                if has("hangs") {
                    loop {
                        std::thread::sleep(std::time::Duration::from_secs(60));
                    }
                }
            }
            Event::UnmapNotify(_) => say("put away".into()),
            Event::ConfigureNotify(e) => say(format!("size {}x{}", e.width, e.height)),
            Event::ClientMessage(e) if e.data.as_data32()[0] == atoms.WM_DELETE_WINDOW => {
                say("asked to close".into());
                if !has("stubborn") {
                    say("saved".into());
                    return Ok(());
                }
            }
            _ => {}
        }
        conn.flush()?;
    }
}
