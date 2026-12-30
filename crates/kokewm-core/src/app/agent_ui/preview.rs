// SPDX-License-Identifier: GPL-3.0-or-later
//! Pictures of the consent controls as they are painted, for a look at them without a GPU or
//! a session: the real panels and system fonts, through the scanout's own conversion onto
//! koke-render's CPU reference. Run by hand; it writes `target/panel-preview/*.png`.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use koke_geom::{Framebuffer, OutputFrame, Rect, Scale120};
use koke_text::FontLibrary;

use super::View;
use super::motion::ButtonPaints;
use super::rich::Rich;
use super::samples::samples;
use super::typography::{BitmapReason, Reader, SetLine, TextSet, Typeset, Typography};
use crate::app::fontconfig::Fontconfig;
use crate::input::OutputId;
use crate::vk_smithay::scanout_picture::ScanoutPicture;

const BACKDROP: [f32; 4] = [0.42, 0.45, 0.50, 1.];
const WINDOW: [f32; 4] = [0.74, 0.76, 0.79, 1.];

/// A picture to paint on any thread.
struct Picture {
    path: PathBuf,
    windows: Vec<Rect<i32, Framebuffer>>,
    panel: ScanoutPicture,
}

#[test]
#[ignore = "writes pictures in the system's fonts to look at"]
fn preview() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/panel-preview");
    std::fs::create_dir_all(&dir).unwrap();
    let mut text = Typography::default();
    text.set_fonts(FontLibrary::matched(Arc::new(Fontconfig), "ja_JP.UTF-8"));
    let (mut pictures, mut problems) = (Vec::new(), Vec::new());
    let only = std::env::var("KOKE_PREVIEW").ok();
    for (scale, name) in [(120, "1"), (150, "1.25"), (180, "1.5"), (240, "2")] {
        for sample in samples(Scale120::from_wire(scale).unwrap()) {
            let name = format!("{}-{name}", sample.name);
            if only
                .as_ref()
                .is_some_and(|list| !list.split(',').any(|n| name.ends_with(n)))
            {
                continue;
            }
            if scale == 120
                && matches!(
                    sample.name.as_str(),
                    "ja-joint-window" | "ja-closing-limit" | "ja-partial"
                )
            {
                let frame = sample.view.frame;
                let layout = super::Layout::new(&sample.view).unwrap();
                let mut paint = super::paint::Paint::new(frame);
                for card in &layout.cards {
                    paint.card(card).unwrap();
                }
                let items = paint
                    .shapes
                    .into_iter()
                    .chain(layout.marks.shapes(frame).unwrap().into_iter().flatten())
                    .map(super::ScanoutItem::Shape)
                    .collect();
                pictures.push(Picture {
                    path: dir.join(format!("bitmap-{name}.png")),
                    windows: windows(&sample.view),
                    panel: ScanoutPicture::new(size(frame), &[items]).unwrap(),
                });
            }
            let Some(rich) = Rich::new(&sample.view, sample.language) else {
                eprintln!("{name}: does not fit, the bitmap panel is shown");
                continue;
            };
            let lines = match set(&mut text, rich.set()) {
                Ok(lines) => lines,
                Err(problem) => {
                    problems.push(format!("{name}: {problem}"));
                    continue;
                }
            };
            let frame = sample.view.frame;
            match (rich.items(frame, &lines, &ButtonPaints::default()))
                .and_then(|layers| ScanoutPicture::new(size(frame), &layers))
            {
                Some(panel) => pictures.push(Picture {
                    path: dir.join(format!("{name}.png")),
                    windows: windows(&sample.view),
                    panel,
                }),
                None => problems.push(format!("{name}: cannot be painted")),
            }
        }
    }
    let next = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(6));
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                while let Some(picture) = pictures.get(next.fetch_add(1, Ordering::Relaxed)) {
                    picture.write();
                }
            });
        }
    });
    eprintln!("{} pictures in {}", pictures.len(), dir.display());
    assert!(problems.is_empty(), "{problems:#?}");
    assert!(!pictures.is_empty());
}

/// `set` in fonts, or why not and for which of its lines.
pub(super) fn set(text: &mut Typography, set: &TextSet) -> Result<Vec<Rc<SetLine>>, String> {
    let reason = match settled(text, set) {
        Typeset::Fonts(lines) => return Ok(lines),
        Typeset::Bitmap(reason) => reason,
    };
    let refused: Vec<_> = (set.lines.iter())
        .filter(|&line| {
            let alone = TextSet {
                scale: set.scale,
                lines: vec![line.clone()],
            };
            matches!(settled(text, &alone), Typeset::Bitmap(_))
        })
        .collect();
    Err(format!("{reason:?}: {refused:#?}"))
}

fn settled(text: &mut Typography, set: &TextSet) -> Typeset {
    let mut typeset = text.typeset(Reader::Controls(OutputId(0)), set);
    for _ in 0..10_000 {
        if text.poll() {
            typeset = text.typeset(Reader::Controls(OutputId(0)), set);
        }
        if !matches!(typeset, Typeset::Bitmap(BitmapReason::Loading)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    typeset
}

fn size(frame: OutputFrame) -> (u32, u32) {
    let size = frame.mode_size();
    (size.w() as u32, size.h() as u32)
}

fn windows(view: &View) -> Vec<Rect<i32, Framebuffer>> {
    let origin = view.frame.origin();
    let scale = view.frame.scale().as_f64();
    let px = |v: f64, origin: i32| ((v - f64::from(origin)) * scale).round() as i32;
    (view.windows.values())
        .filter_map(|(_, area)| *area)
        .filter_map(|r| {
            Rect::from_edges(
                px(r.left(), origin.x()),
                px(r.top(), origin.y()),
                px(r.right(), origin.x()),
                px(r.bottom(), origin.y()),
            )
            .ok()
        })
        .collect()
}

impl Picture {
    fn write(&self) {
        let windows: Vec<_> = self.windows.iter().map(|&w| (w, WINDOW)).collect();
        let pixels = self.panel.paint_over(BACKDROP, &windows);
        let (width, height) = self.panel.size();
        let file = std::fs::File::create(&self.path).unwrap();
        let mut encoder = png::Encoder::new(file, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&pixels).unwrap();
        writer.finish().unwrap();
    }
}
