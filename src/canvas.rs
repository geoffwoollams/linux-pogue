//! The window the title bar and the menu are drawn in: one of its own, above the game's. The game's window isn't touched
//! by it, so where nothing of ours is seen the game draws as if this program weren't there.
use pogue_overlay::overlay::{Layer, LayerId, Overlay};
use std::borrow::Cow;
use std::collections::HashMap;
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::render::{self, ConnectionExt as _, CreatePictureAux, PictOp, Picture, Pictformat, Transform};
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

pub type Fail = Box<dyn std::error::Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn holds(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }

    /// With fractional scaling places and sizes are rounded.
    pub fn covers(&self, other: &Rect) -> bool {
        self.x <= other.x + 2 && self.y <= other.y + 2 && self.x + self.w >= other.x + other.w - 2 && self.y + self.h >= other.y + other.h - 2
    }
}

struct Texture {
    generation: u32,
    pixmap: Pixmap,
    picture: Picture,
}

pub struct Canvas {
    pub window: Window,
    /// The window manager leaves it alone: for desktops without one, and for gamescope.
    pub free: bool,
    /// Made for a full screen.
    pub full: bool,
    pub place: Rect,
    /// How far the window goes on below what is drawn, where nothing of it is there.
    pub below: i32,
    /// How often it was put back where it belongs.
    pub again: u32,
    pub shown: bool,
    gc: Gcontext,
    format: Pictformat,
    target: Picture,
    back: Option<(Pixmap, Picture, i32, i32)>,
    textures: HashMap<u8, Texture>,
    parts: Vec<[i32; 4]>,
    /// How many lines there is something in, if not all: those of the title bar.
    top: Option<i32>,
    /// The rest has to be emptied too the next time.
    pub whole: bool,
    /// Nothing mixes windows, so what isn't drawn is black.
    solid: bool,
}

/// What windows with see-through parts are made with.
#[derive(Clone, Copy)]
pub struct Looks {
    visual: Visualid,
    colormap: Colormap,
    format: Pictformat,
}

impl Looks {
    pub fn new(conn: &RustConnection, screen: usize) -> Result<Looks, Fail> {
        let screen = &conn.setup().roots[screen];
        let visual = screen.allowed_depths.iter().filter(|d| d.depth == 32).flat_map(|d| &d.visuals)
            .find(|v| v.class == VisualClass::TRUE_COLOR && v.red_mask == 0xff0000).ok_or("no window here can be seen through")?.visual_id;
        let formats = conn.render_query_pict_formats()?.reply()?.formats;
        let format = formats.iter().find(|f| f.depth == 32 && f.type_ == render::PictType::DIRECT && f.direct.alpha_shift == 24 && f.direct.alpha_mask == 255
            && f.direct.red_shift == 16 && f.direct.blue_shift == 0).ok_or("no pictures here can be seen through")?.id;
        let colormap = conn.generate_id()?;
        conn.create_colormap(ColormapAlloc::NONE, colormap, screen.root, visual)?;
        Ok(Looks { visual, colormap, format })
    }
}

impl Canvas {
    pub fn new(conn: &RustConnection, root: Window, looks: Looks, free: bool, full: bool, solid: bool) -> Result<Canvas, Fail> {
        let (window, gc, target) = (conn.generate_id()?, conn.generate_id()?, conn.generate_id()?);
        let events = EventMask::EXPOSURE | EventMask::KEY_PRESS | EventMask::KEY_RELEASE | EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE
            | EventMask::POINTER_MOTION | EventMask::LEAVE_WINDOW | EventMask::FOCUS_CHANGE | EventMask::STRUCTURE_NOTIFY;
        conn.create_window(32, window, root, 0, 0, 1, 1, 0, WindowClass::INPUT_OUTPUT, looks.visual,
            &CreateWindowAux::new().background_pixmap(x11rb::NONE).border_pixel(0).colormap(looks.colormap).override_redirect(u32::from(free)).event_mask(events))?;
        conn.create_gc(gc, window, &CreateGCAux::new().graphics_exposures(0))?;
        conn.render_create_picture(target, window, looks.format, &CreatePictureAux::new())?;
        Ok(Canvas {
            window, free, full, place: Rect::default(), below: 0, again: 0, shown: false, gc, format: looks.format, target, back: None, textures: HashMap::new(), parts: vec![], top: None, whole: true, solid,
        })
    }

    pub fn destroy(mut self, conn: &RustConnection) {
        self.forget(conn);
        let _ = conn.render_free_picture(self.target);
        let _ = conn.free_gc(self.gc);
        let _ = conn.destroy_window(self.window);
    }

    /// Without its pictures, which are as large as the screen.
    fn forget(&mut self, conn: &RustConnection) {
        for (_, t) in self.textures.drain() {
            let _ = conn.render_free_picture(t.picture);
            let _ = conn.free_pixmap(t.pixmap);
        }
        if let Some((pixmap, picture, ..)) = self.back.take() {
            let _ = conn.render_free_picture(picture);
            let _ = conn.free_pixmap(pixmap);
        }
    }

    pub fn put(&mut self, conn: &RustConnection, place: Rect) -> Result<(), Fail> {
        if self.place != place {
            self.place = place;
            self.again = 0;
            self.whole = true;
            self.put_again(conn)?;
        }
        Ok(())
    }

    pub fn put_again(&self, conn: &RustConnection) -> Result<(), Fail> {
        let (at, h) = (self.place, self.place.h + self.below);
        if !self.free {
            // the user's own wish for a place, which window managers keep to, and no other size
            let mut hints = [0u32; 18];
            hints[..9].copy_from_slice(&[3 | 3 << 4 | 1 << 9, at.x as u32, at.y as u32, at.w as u32, h as u32, at.w as u32, h as u32, at.w as u32, h as u32]);
            hints[17] = 10;
            conn.change_property32(PropMode::REPLACE, self.window, AtomEnum::WM_NORMAL_HINTS, AtomEnum::WM_SIZE_HINTS, &hints)?;
        }
        conn.configure_window(self.window, &ConfigureWindowAux::new().x(at.x).y(at.y).width(at.w.max(1) as u32).height(h.max(1) as u32))?;
        Ok(())
    }

    /// Where it is there at all: for the pointer too.
    pub fn shape(&mut self, conn: &RustConnection, parts: Vec<[i32; 4]>) -> Result<(), Fail> {
        if self.parts != parts {
            let all: Vec<Rectangle> = parts.iter().map(|&[x, y, w, h]| Rectangle { x: x as i16, y: y as i16, width: w.max(0) as u16, height: h.max(0) as u16 }).collect();
            conn.shape_rectangles(shape::SO::SET, shape::SK::BOUNDING, ClipOrdering::UNSORTED, self.window, 0, 0, &all)?;
            self.parts = parts;
            self.whole = true;
        }
        Ok(())
    }

    pub fn only_top(&mut self, lines: Option<i32>) {
        if self.top != lines {
            self.top = lines;
            self.whole = true;
        }
    }

    pub fn show(&mut self, conn: &RustConnection, show: bool) -> Result<(), Fail> {
        if self.shown != show {
            self.shown = show;
            self.whole = true;
            if show {
                if self.free {
                    conn.configure_window(self.window, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE))?;
                }
                conn.map_window(self.window)?;
            } else {
                conn.unmap_window(self.window)?;
                self.forget(conn);
            }
        }
        Ok(())
    }

    /// Draws what the overlay has, `left` to the right of the window's edge.
    pub fn draw(&mut self, conn: &RustConnection, overlay: &mut Overlay, left: i32) -> Result<(), Fail> {
        let (w, all) = (self.place.w.max(1), self.place.h.max(1));
        let h = self.top.map_or(all, |t| t.clamp(1, all));
        if self.back.is_none_or(|b| (b.2, b.3) != (w, h)) {
            if let Some((pixmap, picture, ..)) = self.back.take() {
                conn.render_free_picture(picture)?;
                conn.free_pixmap(pixmap)?;
            }
            let (pixmap, picture) = (conn.generate_id()?, conn.generate_id()?);
            conn.create_pixmap(32, pixmap, self.window, w as u16, h as u16)?;
            conn.render_create_picture(picture, pixmap, self.format, &CreatePictureAux::new())?;
            self.back = Some((pixmap, picture, w, h));
        }
        let back = self.back.unwrap();
        let clear = render::Color { red: 0, green: 0, blue: 0, alpha: if self.solid { 0xffff } else { 0 } };
        conn.render_fill_rectangles(PictOp::SRC, back.1, clear, &[Rectangle { x: 0, y: 0, width: w as u16, height: h as u16 }])?;
        for layer in overlay.layers() {
            let texture = self.texture(conn, &layer)?;
            let sized = (layer.canvas.width, layer.canvas.height) == (layer.width, layer.height);
            let scale = |from: i32, to: i32| if sized { 65536 } else { (from as i64 * 65536 / to.max(1) as i64) as i32 };
            conn.render_set_picture_transform(texture, Transform {
                matrix11: scale(layer.canvas.width, layer.width), matrix12: 0, matrix13: 0,
                matrix21: 0, matrix22: scale(layer.canvas.height, layer.height), matrix23: 0,
                matrix31: 0, matrix32: 0, matrix33: 65536,
            })?;
            conn.render_set_picture_filter(texture, if sized { b"nearest" } else { b"bilinear" }, &[])?;
            let mask = if layer.opacity < 1.0 {
                let mask = conn.generate_id()?;
                conn.render_create_solid_fill(mask, render::Color { red: 0, green: 0, blue: 0, alpha: (layer.opacity.max(0.0) * 65535.0) as u16 })?;
                mask
            } else {
                x11rb::NONE
            };
            conn.render_composite(PictOp::OVER, texture, mask, back.1, 0, 0, 0, 0, (layer.x + left) as i16, layer.y as i16, layer.width as u16, layer.height as u16)?;
            if mask != x11rb::NONE {
                conn.render_free_picture(mask)?;
            }
        }
        conn.copy_area(back.0, self.window, self.gc, 0, 0, 0, 0, w as u16, h as u16)?;
        if std::mem::take(&mut self.whole) && h < all {
            conn.render_fill_rectangles(PictOp::SRC, self.target, clear, &[Rectangle { x: 0, y: h as i16, width: w as u16, height: (all - h) as u16 }])?;
        }
        Ok(())
    }

    /// The layer's picture at the X server, brought up to date.
    fn texture(&mut self, conn: &RustConnection, layer: &Layer) -> Result<Picture, Fail> {
        let id = match layer.id {
            LayerId::Tint => 0,
            LayerId::Panel => 1,
            LayerId::Bar => 2,
        };
        let canvas = layer.canvas;
        let mut changed = (layer.changed.left.max(0), layer.changed.top.max(0), layer.changed.right.min(canvas.width), layer.changed.bottom.min(canvas.height));
        if self.textures.get(&id).is_none_or(|t| t.generation != canvas.generation) {
            if let Some(old) = self.textures.remove(&id) {
                conn.render_free_picture(old.picture)?;
                conn.free_pixmap(old.pixmap)?;
            }
            let (pixmap, picture) = (conn.generate_id()?, conn.generate_id()?);
            conn.create_pixmap(32, pixmap, self.window, canvas.width as u16, canvas.height as u16)?;
            conn.render_create_picture(picture, pixmap, self.format, &CreatePictureAux::new().repeat(render::Repeat::PAD))?;
            self.textures.insert(id, Texture { generation: canvas.generation, pixmap, picture });
            changed = (0, 0, canvas.width, canvas.height);
        }
        let texture = &self.textures[&id];
        let (x, top, right, bottom) = changed;
        if right > x && bottom > top {
            let width = (right - x) as usize;
            // as many rows as one request holds
            let rows = ((conn.maximum_request_bytes() - 64) / (width * 4)).clamp(1, 1024);
            let mut y = top as usize;
            while y < bottom as usize {
                let count = rows.min(bottom as usize - y);
                let row = |y: usize| &canvas.pixels[y * canvas.width as usize + x as usize..][..width];
                // whole rows follow each other as they are
                let data = if width == canvas.width as usize {
                    Cow::Borrowed(&canvas.pixels[y * width..(y + count) * width])
                } else {
                    Cow::Owned((y..y + count).flat_map(row).copied().collect())
                };
                conn.put_image(ImageFormat::Z_PIXMAP, texture.pixmap, self.gc, width as u16, count as u16, x as i16, y as i16, 0, 32, bytes(&data))?;
                y += count;
            }
        }
        Ok(texture.picture)
    }
}

/// Pixels as they are sent: the lowest byte first, which is how they are here too.
fn bytes(pixels: &[u32]) -> &[u8] {
    const { assert!(cfg!(target_endian = "little")) };
    // SAFETY: the same memory, and any bytes are bytes
    unsafe { std::slice::from_raw_parts(pixels.as_ptr().cast(), std::mem::size_of_val(pixels)) }
}

/// What a window shows, as a PNG file.
pub fn picture(conn: &RustConnection, window: Window, path: &std::path::Path) -> Result<(), Fail> {
    let size = conn.get_geometry(window)?.reply()?;
    let image = conn.get_image(ImageFormat::Z_PIXMAP, window, 0, 0, size.width, size.height, !0)?.reply()?;
    let (width, height) = (size.width as usize, size.height as usize);
    if !matches!(image.depth, 24 | 32) || image.data.len() < width * height * 4 {
        return Err(format!("a window of depth {}", image.depth).into());
    }
    let rgb: Vec<u8> = image.data.chunks_exact(4).take(width * height).flat_map(|p| [p[2], p[1], p[0]]).collect();
    std::fs::create_dir_all(path.parent().unwrap())?;
    let file = std::fs::File::options().write(true).create_new(true).open(path)?;
    let done = write_png(file, width as u32, height as u32, &rgb);
    if done.is_err() {
        // as on a full disk: half a picture is none
        let _ = std::fs::remove_file(path);
    }
    done
}

fn write_png(file: std::fs::File, width: u32, height: u32, rgb: &[u8]) -> Result<(), Fail> {
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(rgb)?;
    writer.finish()?;
    Ok(())
}
