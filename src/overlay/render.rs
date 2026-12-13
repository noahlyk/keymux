//! Draws a snapshot into pixels: the tape and the steno keyboard, on a transparent background.
//!
//! The tape runs down the screen with the keyboard at the bottom, on a fully transparent
//! background (unless `background` is set). It is a pure function of (snapshot, config, scale,
//! height), so it is testable without a compositor.
//!
//! Everything that depends only on size (key shapes, glyph masks, column positions, how many
//! tape lines fit) is built once in [`Renderer::new`]. A frame is a handful of fills and mask
//! copies.
//!
//! All text sizes are derived from the overlay's `width`, so one number scales the whole thing,
//! and `text_scale` nudges the text alone.

use super::anim;
use super::geometry::{KeyGroup, Keyboard, Rect};
use super::glyphs::{self, GlyphCache};
use super::merge;
use super::ViewState;
use crate::config::{Half, KeyColor, OverlayConfig};
use crate::steno::erasure::{self, Ink};
use crate::steno::layout::Layout;
use crate::steno::notation::Notation;
use crate::steno::overlay::{
    LookupMode, LookupRow, LookupView, OverlaySnapshot, TapeEntry, TAPE_CAPACITY,
};
use crate::steno::preview::Kind as PreviewKind;
use anyhow::Result;
use rustc_hash::{FxHashMap, FxHasher};
use std::hash::{Hash, Hasher};
use tiny_skia::{
    BlendMode, Color, FillRule, Mask, Paint, Path, PathBuilder, Pixmap, PixmapMut, PixmapPaint,
    Stroke, Transform,
};

/// Space between the content and the left/right edge of the overlay, logical px
const PAD_X: f32 = 10.0;
/// Space between the tape and the keyboard, logical px
const SECTION_GAP: f32 = 20.0;
/// The least `margin_y` that is used, in logical pixels, so the keyboard never touches the
/// screen edge and the tape never starts right at it.
const MIN_MARGIN_Y: f32 = 6.0;
/// The light hairline round an unlit key, logical px
const OUTLINE: f32 = 1.0;
/// How far the dark rim round every key reaches out past its edge, logical px: it gives a key
/// its edge over a light or busy background, where a pale pad or a glow would vanish
const RIM: f32 = 1.5;
/// Radius of a pad's softened corners relative to its width: a small one, so a key reads as a
/// pad and not as a pill. The round ends (the bottom of a bottom-row key, a thumb or a tall key)
/// are not this; they are half the width. A corner that faces another key of the same column
/// is not rounded at all (see [`has_square_bottom`] and [`has_square_top`]).
const PAD_TOP_ROUND: f32 = 0.1;
/// Share of the width inside the padding given to the steno strokes; the words get the rest.
const PAPER_SHARE: f32 = 0.46;
/// How many keys a stroke can have and still be set at full size inside [`PAPER_SHARE`]. The
/// letters are sized from this, not from the 23 keys a tape grid would need: ten and a half covers nearly any
/// stroke people write in practice, so the letters read well above a grid's. A longer stroke is
/// set in the next smaller size of [`STROKE_TIERS`], and the smallest fits every key there is.
const REFERENCE_KEYS: f32 = 11.5;
/// The sizes a stroke is set in, as shares of the full size: a stroke is set in the largest one
/// it fits the paper in. The last one fits a stroke of every key (and an extra key) with no
/// overlap, so letters are never drawn on top of each other.
const STROKE_TIERS: [f32; 4] = [1.0, 0.8, 0.62, 0.42];
/// Space after each steno letter's own width, as a share of the letter: the letter spacing of
/// the strokes, and nothing else (the words are set normally). Small so strokes read as tight as
/// text.
const SLOT_GAP: f32 = 0.04;
/// The words are what you read, so they are at least as big as the strokes
const WORDS_RATIO: f32 = 1.04;
/// Line pitch relative to the words' own height: tight, but the pair underline under a stroke
/// still has room above the next line
const LINE_SPACING: f32 = 0.86;
/// A key's label is this share of the key's width
const LABEL_RATIO: f32 = 0.72;
/// Text size the stroke letters are measured at to size them from the paper; they scale linearly
const PROBE_PX: f32 = 32.0;
/// How far a word's outline may be squeezed (after the smallest of [`STROKE_TIERS`]) and still be kept on one
/// line: past this its strokes wrap onto further lines instead (see `wrap_strokes`)
const MIN_SQUEEZE: f32 = 0.75;
/// Space on each side of the thin rule that divides the strokes of one outline, relative to the
/// stroke letters' size
const RULE_SPACE: f32 = 0.3;
/// Thickness of that rule, relative to the stroke letters' size (never under one pixel)
const RULE_THICKNESS: f32 = 0.07;
/// Space between the outlines of two words of a phrase on one line, relative to the stroke
/// letters' size: wider than a rule's, so words read as separate and strokes as one word's
const GROUP_SPACE: f32 = 1.1;

/// The colour of an add window's verdict: green, red or yellow.
fn verdict_color(verdict: &str) -> Option<[u8; 4]> {
    use crate::steno::add_prompt::{CONFLICT, DUPLICATE, NO_CONFLICTS, REMOVE, UNIQUE};
    match verdict {
        NO_CONFLICTS | UNIQUE => Some([80, 230, 120, 255]),
        CONFLICT | REMOVE => Some([255, 75, 75, 255]),
        DUPLICATE => Some([255, 210, 60, 255]),
        _ => None,
    }
}

/// The overlay's colours: built in, and any of them replaced by a theme file ([`super::theme`]).
///
/// With no background, everything has to read over any wallpaper: text is bright with a dark
/// halo, and unlit keys are a see-through dark glass pad with a light hairline and a dark rim
/// (see [`RIM`]), so they read over white as well as over black.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub panel: [u8; 3],
    pub key: [u8; 4],
    pub outline: [u8; 4],
    /// The dark rim round a key at rest, and the deeper one round a key in the stroke
    pub rim: [u8; 4],
    pub rim_lit: [u8; 4],
    pub label: [u8; 4],
    pub label_lit: [u8; 4],
    /// Lit-key colours by part of the keyboard: left hand amber, thumb vowels blue, right hand
    /// purple, and `*`, `#` and the join key green (Lapwing Lab's palette)
    pub left: [u8; 4],
    pub vowel: [u8; 4],
    pub right: [u8; 4],
    pub misc: [u8; 4],
    /// The steno letters on the tape: secondary to the words
    pub strokes: [u8; 4],
    /// What each stroke typed: the main thing to read
    pub words: [u8; 4],
    pub unmatched: [u8; 4],
    /// What a later stroke took back, and the `-N` counts: there to read, but not on screen
    pub gone: [u8; 4],
    /// A note beside the text, such as a suggested outline: its own colour, so it does not read
    /// as something taken back
    pub hint: [u8; 4],
    /// What a stroke taken by an outline mode resolves to (`=> national`): a muted purple, apart
    /// from the text it is not, the taken-back grey and the suggestions' teal
    pub resolved: [u8; 4],
    /// The soft outline under light text, so it reads over a light window (its opacity follows
    /// the text's)
    pub shadow: [u8; 3],
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            panel: [10, 12, 16],
            key: [20, 20, 22, 46],
            outline: [168, 166, 174, 105],
            rim: [0, 0, 0, 70],
            rim_lit: [0, 0, 0, 90],
            // a little quieter than a lit key's letter, so the stroke stands out
            label: [234, 232, 238, 245],
            label_lit: [8, 12, 16, 255],
            left: [232, 162, 74, 255],
            vowel: [91, 155, 213, 255],
            right: [160, 122, 216, 255],
            misc: [111, 174, 126, 255],
            strokes: [192, 201, 216, 255],
            words: [248, 250, 253, 255],
            unmatched: [255, 120, 120, 255],
            gone: [128, 136, 150, 255],
            hint: [98, 186, 176, 255],
            resolved: [168, 146, 214, 255],
            shadow: glyphs::HALO_TINT,
        }
    }
}

impl Theme {
    /// The tape's text at `opacity` (zero to one) of its full strength.
    fn with_text_opacity(mut self, opacity: f32) -> Self {
        let opacity = opacity.clamp(0.0, 1.0);
        for color in [
            &mut self.strokes,
            &mut self.words,
            &mut self.unmatched,
            &mut self.gone,
            &mut self.hint,
            &mut self.resolved,
        ] {
            color[3] = (f32::from(color[3]) * opacity).round() as u8;
        }
        self
    }

    /// The colour a lit key in `group` is drawn in.
    const fn accent(&self, group: KeyGroup) -> [u8; 4] {
        match group {
            KeyGroup::LeftHand => self.left,
            KeyGroup::Vowel => self.vowel,
            KeyGroup::RightHand => self.right,
            KeyGroup::Misc => self.misc,
        }
    }
}

/// One key of a tape stroke, as drawn: its letter, its colour, and the pair it belongs to (keys one
/// finger plays together share a number and are underlined as one).
struct RunKey {
    ch: char,
    color: [u8; 4],
    /// Keys one finger plays together share a number, and are underlined as one. Only raw key
    /// letters have one: a theory notation's spelling (`N` for `TPH`) is never underlined
    pair: Option<u32>,
}

/// One stroke as drawn: its keys in order
type Run = Vec<RunKey>;
/// One word's outline: its strokes, divided by a thin rule when drawn
type Unit = Vec<Run>;

/// The group number given to an extra key drawn over a standard key that has no group of its
/// own, offset by that key's slot so each such key is a group of its own. The layout's own group
/// ids are the theory's data, so this is kept clear of anything a sane config would use.
const SPLIT_GROUP_BASE: u32 = 1_000_000;

/// A merge group's fused outline and where its label is centred.
struct MergeShape {
    merge: merge::Merge,
    path: Path,
    center: (f32, f32),
}

impl std::borrow::Borrow<merge::Merge> for MergeShape {
    fn borrow(&self) -> &merge::Merge {
        &self.merge
    }
}

pub struct Renderer {
    config: OverlayConfig,
    /// Which keys exist and what they're called. [`Layout::plover`] for now - threading a real
    /// per-theory layout in from the daemon is separate follow-on work.
    layout: Layout,
    theme: Theme,
    scale: f32,
    /// The steno letters' pixel size
    stroke_px: f32,
    /// Buffer size in physical pixels
    size: (u32, u32),
    /// Only when `background` is above zero
    panel: Option<Path>,
    keyboard: Option<Keyboard>,
    /// One pad per key, indexed by slot, built once
    key_shapes: Vec<Path>,
    /// One fused shape per group of keys that can merge, in `merge::resolve`'s order
    merge_shapes: Vec<MergeShape>,
    /// One pad per [`super::geometry::Keyboard::extra`] badge, same order
    extra_shapes: Vec<Path>,
    /// Bottom of the tape area, line pitch and how many lines fit, physical px
    tape_bottom: f32,
    line_height: f32,
    tape_lines: usize,
    /// `tape_lines` and `line_height` as configured (`capped`) and with the tape at full height
    /// (`full`, as with no `tape_lines` cap), for a `{:tape:peek}` held to switch between
    capped: (usize, f32),
    full: (usize, f32),
    /// Which stroke of an animated lookup is lit right now (see [`anim`]); 0 for everything else
    step: usize,
    /// The paper the steno strokes are set in: its left edge, and the right edge they end at, flush
    /// against the words, which start at `words_left` (physical px)
    paper_left: f32,
    paper_right: f32,
    words_left: f32,
    /// The right edge words are clipped at
    words_right: f32,
    labels: GlyphCache,
    strokes: GlyphCache,
    /// The strokes' letters at each of [`STROKE_TIERS`], largest first
    stroke_tiers: Vec<GlyphCache>,
    words: GlyphCache,
    /// The steno layer's theory notation, when it ships one (see [`Self::set_notation`]):
    /// strokes are written in it and the keyboard's groups follow how each stroke is split.
    /// `None`: Plover's notation and the merge groups, exactly as without it
    notation: Option<Notation>,
    /// The fused shape of each key group the notation has drawn so far, by its keys, made the
    /// first time it is needed
    note_shapes: std::collections::HashMap<(u32, String), MergeShape>,
    /// What is drawn once and kept, so a frame redraws only what changed (see [`Layers`])
    layers: Layers,
    /// Every key's shape as rectangles in logical px, for the compositor's blur (see
    /// [`Self::blur_rects`])
    blur_rects: Vec<[i32; 4]>,
}

/// A picture drawn once and laid onto frames: where its top left goes, and its pixels.
struct Sprite {
    x: i32,
    y: i32,
    pixmap: Pixmap,
}

/// Which sprite: a resting key or the rim of a lit one, by slot, or the same of an extra key.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum SpriteId {
    Key(usize),
    Extra(usize),
    Rim(usize),
    RimExtra(usize),
}

/// What a frame is made of that rarely changes, drawn when it does.
///
/// Drawing the panel, every finished tape line and every resting key again for each key press
/// is most of a redraw (3 ms of it at 1x on a full tape), so they are kept as pictures and
/// laid down: the background (panel and finished tape lines) as one copy, each key and each
/// rim as a sprite. A pixel is the same as when it was drawn live, give or take a rounding
/// in the last bit.
#[derive(Default)]
struct Layers {
    /// The panel and the finished tape lines, with what they were made from
    background: Option<(u64, Pixmap)>,
    /// Bumped when something every picture depends on changes (the theory notation)
    epoch: u64,
    sprites: FxHashMap<SpriteId, Option<Sprite>>,
}

impl Layers {
    /// The sprite `id`, made by `make` the first time.
    fn sprite(&mut self, id: SpriteId, make: impl FnOnce() -> Option<Sprite>) -> Option<&Sprite> {
        self.sprites.entry(id).or_insert_with(make).as_ref()
    }
}

/// A sprite of everything `draw` paints around `bounds` (up to `margin` px past it): `draw` is
/// given the sprite's canvas and the whole-pixel offset to add to every coordinate.
fn make_sprite(
    bounds: tiny_skia::Rect,
    margin: f32,
    draw: impl FnOnce(&mut PixmapMut, f32, f32),
) -> Option<Sprite> {
    let x = (bounds.left() - margin).floor() as i32;
    let y = (bounds.top() - margin).floor() as i32;
    let width = ((bounds.right() + margin).ceil() as i32 - x).max(1) as u32;
    let height = ((bounds.bottom() + margin).ceil() as i32 - y).max(1) as u32;
    let mut pixmap = Pixmap::new(width, height)?;
    // Whole pixels, so edges land on the same pixel rows and columns as when drawn in place
    draw(&mut pixmap.as_mut(), -x as f32, -y as f32);
    Some(Sprite { x, y, pixmap })
}

/// Lay `sprite` over `pixmap`, source-over, straight into the pixels. Both are premultiplied
/// RGBA, so a covered pixel is the sprite's plus what shows through it of what is under.
/// (tiny-skia's own `draw_pixmap` runs a general pipeline per pixel and takes several times
/// as long for these small pictures.)
fn blit(pixmap: &mut PixmapMut, sprite: &Sprite) {
    let (width, height) = (pixmap.width() as i32, pixmap.height() as i32);
    let (sprite_width, sprite_height) =
        (sprite.pixmap.width() as i32, sprite.pixmap.height() as i32);
    let (left, right) = (sprite.x.max(0), (sprite.x + sprite_width).min(width));
    let (top, bottom) = (sprite.y.max(0), (sprite.y + sprite_height).min(height));
    if left >= right || top >= bottom {
        return;
    }
    let count = (right - left) as usize * 4;
    let source = sprite.pixmap.data();
    let target = pixmap.data_mut();
    for y in top..bottom {
        let from = (((y - sprite.y) * sprite_width + (left - sprite.x)) * 4) as usize;
        let to = ((y * width + left) * 4) as usize;
        for (over, under) in source[from..from + count]
            .as_chunks::<4>()
            .0
            .iter()
            .zip(target[to..to + count].as_chunks_mut::<4>().0.iter_mut())
        {
            match over[3] {
                0 => {}
                255 => *under = *over,
                alpha => {
                    let through = 255 - u32::from(alpha);
                    for (under, &over) in under.iter_mut().zip(over) {
                        let scaled = u32::from(*under) * through + 128;
                        // x / 255, rounded
                        let shown = (scaled + (scaled >> 8)) >> 8;
                        *under = (u32::from(over) + shown).min(255) as u8;
                    }
                }
            }
        }
    }
}

/// A key at rest: its rim, pad, hairline and letter.
fn rest_sprite(
    shape: &Path,
    rect: Rect,
    label: char,
    labels: &mut GlyphCache,
    theme: &Theme,
    scale: f32,
) -> Option<Sprite> {
    let outline = Stroke {
        width: OUTLINE * scale,
        ..Stroke::default()
    };
    let margin = RIM.mul_add(scale, glyphs::HALO_PAD as f32 + 3.0);
    make_sprite(shape.bounds(), margin, |pixmap, dx, dy| {
        let Some(moved) = shape.clone().transform(Transform::from_translate(dx, dy)) else {
            return;
        };
        rim(pixmap, &moved, theme.rim, scale);
        fill(pixmap, &moved, theme.key);
        stroke(pixmap, &moved, theme.outline, &outline);
        let glyph_width = labels.get(label).advance;
        let baseline = rect.y + labels.ascent().mul_add(0.72, rect.h) / 2.0;
        draw_char(
            pixmap,
            labels,
            label,
            rect.x + (rect.w - glyph_width) / 2.0 + dx,
            baseline + dy,
            theme.label,
            scale,
        );
    })
}

/// The rim of a lit key.
fn rim_sprite(shape: &Path, color: [u8; 4], scale: f32) -> Option<Sprite> {
    make_sprite(shape.bounds(), RIM.mul_add(scale, 2.0), |pixmap, dx, dy| {
        if let Some(moved) = shape.clone().transform(Transform::from_translate(dx, dy)) {
            rim(pixmap, &moved, color, scale);
        }
    })
}

/// A lookup row laid out: its outline in lines of units (empty when the outline is not steno and
/// is drawn as plain text instead), its words wrapped, and how many lines it takes
struct RowPlan {
    outline: Vec<Vec<Unit>>,
    /// The outline as plain wrapped text, only when it did not parse as steno
    plain: Vec<String>,
    text: Vec<String>,
    /// Whether the outline and the words are paired word for word (a phrase), so both have the
    /// same lines and neither is centred against the other
    paired: bool,
    lines: usize,
}

impl Renderer {
    /// The strokes a lookup walks through on the keyboard: all of its best outline's, or just the
    /// first (the `hint`) from a daemon that sent no more. Empty when there is nothing to light.
    #[must_use]
    pub fn lookup_strokes(view: &LookupView) -> Vec<u32> {
        if !view.strokes.is_empty() {
            view.strokes.clone()
        } else if view.hint != 0 {
            vec![view.hint]
        } else {
            Vec::new()
        }
    }

    /// Light stroke `step` of an animated lookup from now on (taken modulo how many there are).
    pub const fn set_step(&mut self, step: usize) {
        self.step = step;
    }

    #[must_use]
    pub const fn step(&self) -> usize {
        self.step
    }

    /// Lay the overlay out for `config` on a surface `height` logical pixels tall, at an
    /// integer output `scale`. The tape takes all the height the keyboard leaves.
    pub fn new(config: &OverlayConfig, scale: u32, height: u32) -> Result<Self> {
        Self::with_layout(config, scale, height, Layout::plover())
    }

    /// Like [`Self::new`], for a specific theory's own key layout instead of [`Layout::plover`].
    pub fn with_layout(
        config: &OverlayConfig,
        scale: u32,
        height: u32,
        mut layout: Layout,
    ) -> Result<Self> {
        // The config's group overrides apply over the layout's own; a bad name is dropped
        // (`keymux check` warns about it) rather than refusing to draw
        for (name, group) in &config.key_groups {
            if let Err(problem) = layout.set_key_group(name, *group) {
                tracing::warn!("overlay key_groups: {problem}");
            }
        }
        let scale = scale.max(1) as f32;
        let bold = glyphs::load_font(config.font.as_deref(), glyphs::BOLD)?;

        let number_slot = layout.number_slot();
        let paper_order = layout.paper_order();

        let width = (config.width as f32 * scale).ceil();
        let height = (height.max(1) as f32 * scale).ceil();
        let (pad_x, pad_y) = (
            PAD_X * scale,
            (config.margin_y as f32).max(MIN_MARGIN_Y) * scale,
        );
        let inner = 2.0f32.mul_add(-pad_x, width);
        let text_scale = config.text_scale.clamp(0.5, 3.0);

        // The keyboard sits at the bottom. Laying it out once at the origin gives its height.
        let keys_height = Keyboard::new(0.0, 0.0, inner, &layout, &config.overlay_overrides)
            .size
            .1;
        let keyboard = config.keyboard.then(|| {
            Keyboard::new(
                pad_x,
                height - pad_y - keys_height,
                inner,
                &layout,
                &config.overlay_overrides,
            )
        });
        let key_width =
            Keyboard::new(0.0, 0.0, inner, &layout, &config.overlay_overrides).keys[1].w;
        // Every size is nudged to where the letters' flat tops and bottoms land on whole pixel
        // rows (`crisp_size`); at an arbitrary size they smear over two rows and the text looks
        // soft. Capitals (key labels, steno letters) snap on `H`, lowercase words on `x`.
        let label_px = glyphs::crisp_size(&bold, key_width * LABEL_RATIO * text_scale, 'H');
        let labels = GlyphCache::new(bold.clone(), label_px);

        // Size the steno letters so that `REFERENCE_KEYS` of them, each as wide as its own letter
        // plus `SLOT_GAP`, fill `PAPER_SHARE` of the width: a typical stroke fills the paper and
        // a longer one is set smaller (see `STROKE_TIERS`). Widths scale linearly with the
        // size, so measure the average letter once at a probe size.
        let mut probe = GlyphCache::new(bold.clone(), PROBE_PX);
        let extra_labels: Vec<char> = (0..layout.extra_keys().len())
            .map(|i| Keyboard::extra_label(&layout, i))
            .collect();
        let letters: Vec<char> = extra_labels
            .iter()
            .copied()
            .chain(
                paper_order
                    .iter()
                    .map(|&slot| Keyboard::label(&layout, slot)),
            )
            .collect();
        let probe_average: f32 = letters
            .iter()
            .map(|&ch| probe.get(ch).advance * (1.0 + SLOT_GAP))
            .sum::<f32>()
            / letters.len().max(1) as f32;
        let paper_width = PAPER_SHARE * inner;
        let stroke_px = glyphs::crisp_size(
            &bold,
            PROBE_PX * paper_width / (REFERENCE_KEYS * probe_average) * text_scale,
            'H',
        );
        let mut strokes = GlyphCache::new(bold.clone(), stroke_px);
        let stroke_tiers = STROKE_TIERS
            .iter()
            .map(|ratio| {
                GlyphCache::new(
                    bold.clone(),
                    glyphs::crisp_size(&bold, stroke_px * ratio, 'H'),
                )
            })
            .collect();
        let words_px = glyphs::crisp_size(&bold, stroke_px * WORDS_RATIO, 'x');
        let mut words = GlyphCache::new(bold, words_px);

        let paper_right = pad_x + paper_width;
        let words_left = stroke_px.mul_add(0.6, paper_right);
        let words_right = width - pad_x;

        let natural_line = (words_px * LINE_SPACING).ceil();
        // Above the `#` bar, or with the number key over half of another key, above the top row
        let tape_bottom = keyboard.as_ref().map_or(height - pad_y, |k| {
            let top = if k.number_split.is_some() {
                k.keys.iter().map(|r| r.y).fold(f32::MAX, f32::min)
            } else {
                k.keys[number_slot].y
            };
            SECTION_GAP.mul_add(-scale, top)
        });
        // The margin is measured to what is seen: the keyboard's bottom edge is `pad_y` above
        // the bottom of the surface, so the tape's first line must put its topmost ink (a
        // capital or a tall letter) `pad_y` below the top. The line box starts a little above
        // that ink (the text is centred in it), so the lines are packed to land the ink there.
        // With `n` lines of height `L`, the top ink is `tape_bottom - n*L + L/2 + k` (k is
        // fixed by the fonts), so a tape that fills the height has `L = area / (n - 1/2)`.
        let cap_top = strokes.get('H').top.min(words.get('d').top) as f32;
        let k = words.ascent() + cap_top - words.line_height() / 2.0;
        let area = (tape_bottom - pad_y + k).max(0.0);
        let fits = (area / natural_line + 0.5).floor() as usize;
        let lines_for = |cap: Option<usize>| {
            let tape_lines = if config.tape {
                fits.min(cap.unwrap_or(usize::MAX)).min(TAPE_CAPACITY)
            } else {
                0
            };
            // A tape that fills the height spreads the leftover (under one line) over its lines,
            // a fraction of a pixel each, so its top ink is exactly the margin. Glyphs snap to
            // whole pixel rows when drawn, so the text stays crisp.
            let line_height = if tape_lines > 0 && tape_lines == fits {
                area / (fits as f32 - 0.5)
            } else {
                natural_line
            };
            (tape_lines, line_height)
        };
        let full = lines_for(None);
        // A capped tape is spaced as the full one is: every line keeps its place above the
        // keyboard when a `{:tape:peek}` lengthens the tape and lets it go again
        let capped = (lines_for(config.tape_lines).0, full.1);
        let (tape_lines, line_height) = capped;

        // Steno pads: a squarish top with slightly softened corners and a fully round bottom.
        // Where two keys of a column go together (`T` over `K`) the corners that face each other
        // are square, so the pair reads as one piece with a seam: a top-row finger key has a
        // square bottom, a bottom-row one a square top. The `#` bar is a rounded rectangle with
        // the same soft corners as the pads. Radii are clamped to fit by `rounded_rect`.
        // A key split in two (`S-` with the join key on its top half) squares the corners where
        // the halves meet, like the two keys of any other column.
        // The top and bottom corner radii of a standard key's pad (the `#` bar excepted)
        let key_shapes = keyboard.as_ref().map_or_else(Vec::new, |k| {
            let soft = k.keys[0].w * PAD_TOP_ROUND;
            k.keys
                .iter()
                .enumerate()
                .filter_map(|(slot, r)| {
                    if slot == number_slot {
                        // Over half of a standard key (`"#": SplitKey(..)`), shaped like an
                        // extra key there: square where it meets the other half
                        return match k.number_split {
                            Some((over, half)) => {
                                let (top, bottom) = half_radii(over, half, soft);
                                rounded_rect(*r, top, bottom)
                            }
                            None => rounded_rect(*r, soft, soft),
                        };
                    }
                    let (top, bottom) = pad_radii(k, slot);
                    rounded_rect(*r, top, bottom)
                })
                .collect()
        });
        // Groups of keys drawn as one while all are in the stroke (see `merge`)
        let merge_shapes = keyboard.as_ref().map_or_else(Vec::new, |k| {
            let (merges, problems) = merge::resolve(config, &layout, k);
            for problem in problems {
                tracing::warn!("overlay: {problem}");
            }
            merges
                .into_iter()
                .filter_map(|merge| group_shape(k, merge))
                .collect()
        });
        let extra_shapes = keyboard.as_ref().map_or_else(Vec::new, |k| {
            let soft = k.keys[0].w * PAD_TOP_ROUND;
            k.extra
                .iter()
                .zip(&k.splits)
                .zip(k.columns.iter().zip(&k.belows))
                .filter_map(|((r, split), (&column, &below))| match split {
                    // A tall key of its own, shaped like `*`, or a key under a standard one,
                    // shaped like a thumb key: soft on top, round at the bottom
                    None if column || below => rounded_rect(*r, soft, f32::MAX),
                    Some((slot, half)) => {
                        let (top, bottom) = half_radii(*slot, *half, soft);
                        rounded_rect(*r, top, bottom)
                    }
                    None => rounded_rect(*r, soft, soft),
                })
                .collect()
        });
        let panel = (config.background > 0.0)
            .then(|| {
                rounded_rect(
                    Rect {
                        x: 0.0,
                        y: 0.0,
                        w: width,
                        h: height,
                    },
                    0.0,
                    0.0,
                )
            })
            .flatten();

        Ok(Self {
            config: config.clone(),
            layout,
            theme: Theme::default().with_text_opacity(config.text_opacity),
            scale,
            stroke_px,
            size: (width as u32, height as u32),
            panel,
            keyboard,
            key_shapes,
            merge_shapes,
            extra_shapes,
            tape_bottom,
            line_height,
            tape_lines,
            capped,
            full,
            step: 0,
            paper_left: pad_x,
            paper_right,
            words_left,
            words_right,
            labels,
            strokes,
            stroke_tiers,
            words,
            notation: None,
            note_shapes: std::collections::HashMap::new(),
            layers: Layers::default(),
            blur_rects: Vec::new(),
        }
        .with_blur_rects())
    }

    fn with_blur_rects(mut self) -> Self {
        let shapes: Vec<&Path> = self.key_shapes.iter().chain(&self.extra_shapes).collect();
        self.blur_rects = shape_rects(&shapes, self.scale);
        self
    }

    /// The keys' shapes (every key, lit or not, extra keys too) as rectangles `[x, y, width,
    /// height]` in logical (surface) px, one logical pixel's accuracy, so a compositor can blur
    /// exactly what is behind the keys: a round end is a stack of ever narrower rectangles.
    /// Empty without a keyboard.
    #[must_use]
    pub fn blur_rects(&self) -> &[[i32; 4]] {
        &self.blur_rects
    }

    /// Draw in `theme`'s colours from now on (the tape's text still at `text_opacity`).
    pub fn set_theme(&mut self, theme: Theme) {
        let theme = theme.with_text_opacity(self.config.text_opacity);
        if theme == self.theme {
            return;
        }
        self.theme = theme;
        for cache in [&mut self.labels, &mut self.strokes, &mut self.words]
            .into_iter()
            .chain(self.stroke_tiers.iter_mut())
        {
            cache.halo_tint = theme.shadow;
        }
        // Keys at rest and the tape lines are pictures in the old colours
        self.layers.sprites.clear();
        self.layers.epoch += 1;
    }

    /// Write strokes in the steno layer's theory notation from now on: `text` is its notation
    /// file (see [`crate::steno::notation`]), read against this renderer's layout; `None`, or a
    /// file that cannot be read, is Plover's notation, which draws exactly as with no file.
    pub fn set_notation(&mut self, text: Option<&str>) {
        self.notation = text.and_then(|text| {
            Notation::from_json(self.layout.clone(), text)
                .map_err(|e| tracing::warn!("overlay: theory notation not used: {e}"))
                .ok()
                .filter(|notation| !notation.is_plain())
        });
        self.note_shapes.clear();
        // Tape lines are written in the notation: they are drawn again
        self.layers.epoch += 1;
    }

    /// How the lookup's lit stroke splits: the split its stroke in the best row is written with
    /// ([`Self::outline_splits`], what [`Self::outline_units`] writes the row with), so the
    /// keyboard shows the groups the row's text has. `None` (the table) when the row is not steno.
    fn hint_split(&self, lookup: &LookupView, hint: u32) -> Option<Vec<u32>> {
        let row = lookup.rows.first()?;
        let mut strokes: Vec<SplitStroke> = self
            .outline_splits(&row.outline)?
            .into_iter()
            .flatten()
            .collect();
        let lit = Self::lookup_strokes(lookup);
        let matches = |at: usize| strokes.get(at).is_some_and(|(bits, _)| *bits == hint);
        // The stroke whose turn it is of a whole outline stepped through; else the stroke lit,
        // the last one struck in the add window (its outline page), the first in a lookup
        let at = Some(self.step % lit.len().max(1))
            .filter(|&at| lit.len() == strokes.len() && matches(at))
            .or_else(|| {
                if lookup.mode == LookupMode::Add {
                    (0..strokes.len()).rev().find(|&at| matches(at))
                } else {
                    (0..strokes.len()).find(|&at| matches(at))
                }
            })?;
        strokes.swap_remove(at).1
    }

    /// How a stroke being pressed splits: the notation file's own way for that one stroke as a
    /// whole outline, if it has one; otherwise the table (`None`).
    fn chord_split(&self, bits: u32) -> Option<Vec<u32>> {
        self.notation
            .as_ref()?
            .outline_split(&[bits])
            .and_then(|split| split.first().cloned())
    }

    /// How a tape line's stroke is written, the one split its text and the keyboard both use:
    /// the daemon's (its outline's own, or the one a plugin reported), else, for the line still
    /// being pressed, the stroke's own as a one-stroke outline. A line an outline mode writes in
    /// the layout's own keys has no groups at all (`Some` empty).
    fn tape_split(&self, entry: &TapeEntry) -> Option<Vec<u32>> {
        if entry.outline == Some(true) {
            return Some(Vec::new());
        }
        entry.split.clone().or_else(|| {
            (entry.seq == 0)
                .then(|| self.chord_split(entry.stroke))
                .flatten()
        })
    }

    /// The groups the keyboard fuses with a theory notation, and their labels: those of the
    /// stroke it shows, split exactly as that stroke's text is written where it is shown (see
    /// [`Notation::diagram_groups`]): the stroke being pressed as the tape's live line, a lookup's
    /// or the add window's stroke as its row, the last stroke struck as its tape line.
    fn diagram_groups(&self, snapshot: &OverlaySnapshot, hint: u32) -> Vec<(u32, String)> {
        let Some(notation) = &self.notation else {
            return Vec::new();
        };
        if snapshot.chord != 0 {
            let split = self
                .live_entry(snapshot)
                .and_then(|entry| self.tape_split(&entry));
            return notation.diagram_groups(snapshot.chord, split.as_deref());
        }
        if let Some(lookup) = &snapshot.lookup {
            if hint != 0 {
                return notation.diagram_groups(hint, self.hint_split(lookup, hint).as_deref());
            }
            // A lookup with nothing to show lights nothing; the add window keeps the last stroke
            if lookup.mode != LookupMode::Add {
                return Vec::new();
            }
        }
        if snapshot.last == 0 {
            return Vec::new();
        }
        let split = snapshot
            .tape
            .iter()
            .rev()
            .find(|entry| entry.stroke == snapshot.last)
            .map_or_else(
                || self.chord_split(snapshot.last),
                |entry| self.tape_split(entry),
            );
        notation.diagram_groups(snapshot.last, split.as_deref())
    }

    /// Buffer size in physical pixels.
    #[must_use]
    pub const fn size(&self) -> (u32, u32) {
        self.size
    }

    /// How many tape lines fit above the keyboard.
    #[must_use]
    pub const fn tape_lines(&self) -> usize {
        self.tape_lines
    }

    /// Show the tape at full height (`true`: a `{:tape:peek}` stroke is held) or as configured.
    /// The tape is drawn again when that changes how many lines it has.
    fn set_peek(&mut self, on: bool) {
        let (lines, height) = if on { self.full } else { self.capped };
        if (lines, height) != (self.tape_lines, self.line_height) {
            (self.tape_lines, self.line_height) = (lines, height);
            self.layers.epoch += 1;
        }
    }

    /// Draw everything. `pixmap` must be [`Self::size`].
    pub fn draw(&mut self, snapshot: &OverlaySnapshot, pixmap: &mut PixmapMut) {
        self.draw_view(snapshot, ViewState::default(), pixmap);
    }

    /// Draw what `view` leaves showing (runtime `{:tape:hide}` and `{:keyboard:hide}`; the whole
    /// panel hidden is the caller's business: it draws nothing at all). A hidden tape leaves its
    /// place empty, and an open lookup still shows there, since it was asked for.
    pub fn draw_view(
        &mut self,
        snapshot: &OverlaySnapshot,
        view: ViewState,
        pixmap: &mut PixmapMut,
    ) {
        self.set_peek(snapshot.tape_peek);
        let tape_shown = self.tape_lines > 0 && snapshot.lookup.is_none() && !view.tape_hidden;
        // A stroke still being pressed is the newest line, drawn live; the lines above it are
        // the background, redrawn only when they, or where the live line pushes them, change
        let live = if tape_shown {
            self.live_entry(snapshot)
        } else {
            None
        };
        let live_lines = live.as_ref().map_or(0, |entry| self.entry_lines(entry));
        let fingerprint = self.background_fingerprint(snapshot, tape_shown, live_lines);
        let mut background = self.layers.background.take();
        if background.as_ref().map(|(print, _)| *print) != Some(fingerprint) {
            let (width, height) = self.size;
            let mut layer = background
                .map(|(_, layer)| layer)
                .filter(|layer| layer.width() == width && layer.height() == height)
                .or_else(|| Pixmap::new(width, height));
            if let Some(layer) = &mut layer {
                layer.fill(Color::TRANSPARENT);
                let mut canvas = layer.as_mut();
                if let Some(panel) = &self.panel {
                    let [r, g, b] = self.theme.panel;
                    let alpha = (self.config.background.clamp(0.0, 1.0) * 255.0) as u8;
                    fill(&mut canvas, panel, [r, g, b, alpha]);
                }
                if tape_shown {
                    self.draw_finished_tape(snapshot, live_lines, &mut canvas);
                }
            }
            background = layer.map(|layer| (fingerprint, layer));
        }
        if let Some((_, layer)) = &background {
            if layer.data().len() == pixmap.data_mut().len() {
                pixmap.data_mut().copy_from_slice(layer.data());
            } else {
                pixmap.fill(Color::TRANSPARENT);
                pixmap.draw_pixmap(
                    0,
                    0,
                    layer.as_ref(),
                    &PixmapPaint::default(),
                    Transform::identity(),
                    None,
                );
            }
        }
        self.layers.background = background;
        // An open lookup takes the place of the tape
        match &snapshot.lookup {
            Some(lookup) if self.tape_lines > 0 => self.draw_lookup(lookup, pixmap),
            _ => {}
        }
        if let Some(live) = &live {
            self.draw_live_line(live, live_lines, pixmap);
        }
        if self.keyboard.is_some() && !view.keyboard_hidden {
            self.draw_keyboard(snapshot, pixmap);
        }
    }

    /// A lookup's query line: what it is doing, what is typed and the caret.
    fn draw_query(&mut self, view: &LookupView, pixmap: &mut PixmapMut, query_baseline: f32) {
        let paper_right = self.paper_right;
        // The query row: a label where the strokes go, the word with a caret where words go.
        // The label says what the query is actually doing instead of always the same generic
        // word: raw steno notation resolving forward, a whole phrase translating into one
        // outline, or (the default, a single word) the ordinary reverse lookup. Colours reuse
        // the keyboard's own accents, so they read as "this is what that key's colour means"
        // rather than new colours the keyboard doesn't otherwise use.
        let (label, accent) = match view.mode {
            LookupMode::Stroke => ("ENGINE RESOLVER", self.theme.right),
            LookupMode::Phrase => ("TRANSLATOR", self.theme.misc),
            LookupMode::Word => ("LOOKUP", self.theme.vowel),
            // Drawn as its verdict (see `draw_lookup`)
            LookupMode::Add => return,
        };
        draw_text_clipped(
            pixmap,
            &mut self.strokes,
            label,
            self.paper_left,
            query_baseline,
            paper_right,
            accent,
            self.scale,
        );
        let room = 4.0f32.mul_add(-self.scale, self.words_right - self.words_left);
        // Raw steno being typed is an outline like any other, so it is drawn as one while it
        // parses; a half-typed one that does not yet is plain text
        let typed = (view.mode == LookupMode::Stroke)
            .then(|| self.outline_units(view.query.trim()))
            .flatten()
            .filter(|units| units.iter().flatten().any(|run| !run.is_empty()));
        let query_end = if let Some(units) = typed {
            let line = [units.into_iter().flatten().collect::<Unit>()];
            let tier = self.fit_tier(&line, room);
            let width = self.line_width(&line, tier).min(room);
            self.draw_line(
                pixmap,
                &line,
                self.words_left + width,
                room,
                query_baseline,
                1.0,
                0,
                None,
            );
            self.words_left + width
        } else {
            let shown = tail_that_fits(&mut self.words, &view.query, room);
            draw_text_clipped(
                pixmap,
                &mut self.words,
                shown,
                self.words_left,
                query_baseline,
                self.words_right,
                self.theme.words,
                self.scale,
            );
            self.words_left + self.words.measure(shown)
        };
        let caret_x = 2.0f32.mul_add(self.scale, query_end);
        let caret_height = self.words.ascent() * 0.95;
        if let Some(caret) = rounded_rect(
            Rect {
                x: caret_x,
                y: query_baseline - caret_height,
                w: 2.0 * self.scale,
                h: self.words.ascent().mul_add(0.2, caret_height),
            },
            0.0,
            0.0,
        ) {
            fill(pixmap, &caret, accent);
        }
    }

    /// The live lookup, drawn where the tape is and bottom-up like it: the query being typed
    /// sits just above the keyboard, and the results above it, best one nearest. A short
    /// result list doesn't just hug the query line and leave the rest of the tape's height
    /// blank: it spreads out to use the whole area instead (see `row_pitch` below).
    fn draw_lookup(&mut self, view: &LookupView, pixmap: &mut PixmapMut) {
        let baseline_in_line =
            (self.line_height - self.words.line_height()) / 2.0 + self.words.ascent();
        let (bottom, line_height) = (self.tape_bottom, self.line_height);
        // The query always sits snug against the keyboard, one ordinary line up - only the
        // results above it get the extra spacing, so the query doesn't drift away from the
        // keys it's drawn in front of.
        let query_baseline = bottom - line_height + baseline_in_line;
        let paper_right = self.paper_right;
        // The add window's query line is its verdict alone, coloured; the lookup's is the query
        if view.mode == LookupMode::Add {
            if let Some(color) = verdict_color(&view.query) {
                draw_text_clipped(
                    pixmap,
                    &mut self.words,
                    &view.query,
                    self.words_left,
                    query_baseline,
                    self.words_right,
                    color,
                    self.scale,
                );
            }
        } else {
            self.draw_query(view, pixmap, query_baseline);
        }

        // Results, best nearest the query. A message when there is nothing to list.
        let room_for = self.tape_lines.saturating_sub(1);
        if view.rows.is_empty() {
            // The add window says nothing it has not been asked
            if view.mode == LookupMode::Add {
                return;
            }
            let message = if view.query.trim().is_empty() {
                "Type a word. Esc to close."
            } else {
                "No stroke found."
            };
            draw_text_clipped(
                pixmap,
                &mut self.strokes,
                message,
                self.paper_left,
                query_baseline - line_height,
                self.words_right,
                with_alpha(self.theme.strokes, 170),
                self.scale,
            );
            return;
        }
        // How many lines each row needs - the wider of its outline and its word, since both
        // share the row - stopping once the panel's line budget is used up rather than ever
        // truncating a long outline or a long phrase with an ellipsis. A row that would only
        // partly fit is left off entirely, so the ones shown always get full text.
        let (outline_max, words_max) = (
            paper_right - self.paper_left,
            self.words_right - self.words_left,
        );
        let mut shown_rows = Vec::with_capacity(view.rows.len());
        let mut used = 0usize;
        for row in &view.rows {
            // A title has nothing beside it, so it may run across the whole panel
            let title = view.mode == LookupMode::Add && row.text.is_empty();
            let widest = if title {
                self.words_right - self.paper_left
            } else {
                outline_max
            };
            let plan = self.plan_row(row, widest, words_max);
            if used + plan.lines > room_for {
                break;
            }
            used += plan.lines;
            shown_rows.push((row, plan));
        }
        // A single short result is pushed up with some breathing room above the query instead
        // of sitting squeezed right against it, so it still makes use of the tape's height - but
        // only when there's just one row to place. With several results (plain word lookup's
        // usual case, one candidate per row), spreading that same leftover room across every
        // gap *between* them read as a wall of blank lines separating otherwise-related words;
        // those always stack at the plain `line_height`, one right after another, like a list.
        const MAX_GAP_RATIO: f32 = 0.6;
        let max_gap = MAX_GAP_RATIO * line_height;
        let gap_each = if shown_rows.len() == 1 {
            ((room_for as f32 - used as f32) * line_height).clamp(0.0, max_gap)
        } else {
            0.0
        };

        // The best result's outline is played stroke by stroke on the keyboard; its text shows
        // which one by keeping that stroke at full strength and dimming the rest
        let playing = Self::lookup_strokes(view).len() > 1;
        let step = self.step;
        let mut block_top = bottom - line_height; // the query's own block, already placed
        for (row, plan) in shown_rows {
            let row_height = plan.lines as f32 * line_height;
            let row_bottom = block_top - gap_each;
            let row_top = row_bottom - row_height;
            block_top = row_top;
            // The word as typed is full strength; words that merely start with it a bit less
            let strength = if row.text == view.query.trim() {
                1.0
            } else {
                0.88
            };
            let text_color = fade_color(self.theme.words, strength);
            // A phrase's two columns have the same lines; otherwise the shorter one is centred
            // within the row's height rather than pinned to its top, so it does not read as
            // orphaned above a tall gap
            let top = |col_lines: usize| {
                if plan.paired {
                    row_top + baseline_in_line
                } else {
                    ((plan.lines - col_lines) as f32 / 2.0).mul_add(line_height, row_top)
                        + baseline_in_line
                }
            };
            let lit = (playing
                && view
                    .rows
                    .first()
                    .is_some_and(|best| std::ptr::eq(row, best)))
            .then(|| step % Self::lookup_strokes(view).len());
            if plan.outline.is_empty() {
                // Not steno: drawn as plain text
                draw_lines(
                    pixmap,
                    &mut self.strokes,
                    &plan.plain,
                    self.paper_left,
                    top(plan.plain.len()),
                    line_height,
                    fade_color(self.theme.strokes, strength),
                    self.scale,
                );
            } else {
                // The strokes, coloured and underlined like the tape's, flush against the words
                let mut first = 0usize;
                let start = top(plan.outline.len());
                for (n, line) in plan.outline.iter().enumerate() {
                    self.draw_line(
                        pixmap,
                        line,
                        paper_right,
                        outline_max,
                        line_height.mul_add(n as f32, start),
                        strength,
                        first,
                        lit,
                    );
                    first += line.iter().map(Vec::len).sum::<usize>();
                }
            }
            draw_lines(
                pixmap,
                &mut self.words,
                &plan.text,
                self.words_left,
                top(plan.text.len()),
                line_height,
                text_color,
                self.scale,
            );
        }
    }

    fn draw_keyboard(&mut self, snapshot: &OverlaySnapshot, pixmap: &mut PixmapMut) {
        let Some(keyboard) = &self.keyboard else {
            return;
        };
        // A lookup lights a stroke of its best result: the first for a single stroke, and for
        // several the one whose turn it is (see `anim`)
        let mut hint = snapshot.lookup.as_ref().map_or(0, |lookup| {
            let strokes = Self::lookup_strokes(lookup);
            if strokes.is_empty() {
                0
            } else {
                strokes[self.step % strokes.len()]
            }
        });
        // With a theory notation, the groups are how the stroke shown is written where it is
        // written, from the same split as that text (see `Self::diagram_groups`)
        let note_groups = if self.config.merge_keys {
            self.diagram_groups(snapshot, hint)
        } else {
            Vec::new()
        };
        // Let go, the keyboard keeps the last stroke, drawn exactly as when its keys were held:
        // full strength and the same groups. In the add window that is its outline; in a lookup
        // it is the stroke of the best result being shown, also at full strength, grouped as
        // that outline is written. The next keys down take over, dimming as they ever do (with a
        // lookup open, its hint is then drawn dim beside them).
        let pinned;
        let lookup_hint = matches!(&snapshot.lookup, Some(lookup) if lookup.mode != LookupMode::Add)
            && hint != 0
            && snapshot.chord == 0;
        let shown = match &snapshot.lookup {
            Some(lookup) if lookup.mode != LookupMode::Add => {
                if lookup_hint {
                    hint
                } else {
                    0
                }
            }
            Some(_) if hint != 0 => hint,
            _ if snapshot.chord != 0 => snapshot.chord,
            _ => snapshot.last,
        };
        let snapshot = if snapshot.held == 0 && shown != 0 {
            hint = 0;
            pinned = OverlaySnapshot {
                chord: shown,
                held: shown,
                ..snapshot.clone()
            };
            &pinned
        } else {
            snapshot
        };
        let lit = snapshot.held | snapshot.chord | hint;
        // Each group's shape is made the first time it is drawn; a group whose keys do not touch
        // (`A` and `EU` of `AEU`, the star between) is drawn as its keys, each with its label.
        let note_groups = if lit == 0 { Vec::new() } else { note_groups };
        let number_slot = self.layout.number_slot();
        let mut note_keys: Vec<(u32, String)> = Vec::new();
        for (bits, label) in &note_groups {
            let slots: Vec<usize> = (0..number_slot).filter(|s| bits & (1 << s) != 0).collect();
            let rects: Vec<Rect> = slots.iter().map(|&slot| keyboard.keys[slot]).collect();
            let parts: Vec<Vec<usize>> =
                if merge::links(&rects, keyboard.keys[1].w * merge::NEIGHBOUR_GAP).is_some() {
                    vec![slots]
                } else {
                    slots.into_iter().map(|slot| vec![slot]).collect()
                };
            for slots in parts {
                let part = slots.iter().fold(0u32, |b, &slot| b | (1 << slot));
                let key = (part, label.clone());
                if !self.note_shapes.contains_key(&key) {
                    let group = merge::Merge {
                        slots,
                        bits: part,
                        label: Some(label.clone()),
                        bridge: true,
                    };
                    if let Some(shape) = group_shape(keyboard, group) {
                        self.note_shapes.insert(key.clone(), shape);
                    }
                }
                note_keys.push(key);
            }
        }
        // Groups of keys all in the stroke fuse into one shape (the biggest group wins where
        // they overlap); the fused keys are lit by it, not on their own. With a theory notation
        // the hands' groups are its own, and only the thumbs and star fuse by the merge groups
        let fused: Vec<&MergeShape> = if !self.config.merge_keys {
            Vec::new()
        } else if let Some(notation) = &self.notation {
            let middle = (self.layout.left_end()..self.layout.right_start())
                .fold(0u32, |bits, slot| bits | (1 << slot));
            // A file that lists its known splits fuses the vowel keys by them too; one that does
            // not fuses its hands' groups, and the thumbs and star by the merge groups
            let strict = notation.is_strict();
            note_keys
                .iter()
                .filter(|(bits, _)| strict || bits & middle == 0)
                .filter_map(|key| self.note_shapes.get(key))
                .chain(
                    merge::select(&self.merge_shapes, if strict { 0 } else { lit & middle })
                        .into_iter()
                        .map(|i| &self.merge_shapes[i]),
                )
                .collect()
        } else {
            merge::select(&self.merge_shapes, lit)
                .into_iter()
                .map(|i| &self.merge_shapes[i])
                .collect()
        };
        let fused_bits = fused.iter().fold(0, |bits, shape| bits | shape.merge.bits);
        let relabelled_bits = fused.iter().fold(0, |bits, shape| {
            if shape.merge.label.is_some() {
                bits | shape.merge.bits
            } else {
                bits
            }
        });
        // Whole group held: full strength; otherwise some of it is only still in the stroke
        let fused_look = |shape: &MergeShape| {
            let merge = &shape.merge;
            let accent = self.theme.accent(Keyboard::group(merge.slots[0]));
            let held = snapshot.held & merge.bits == merge.bits;
            (accent, held)
        };
        // A lit key has a crisp dark rim, painted for every lit key before any key is filled,
        // so no rim ever lies over a neighbouring key
        for (slot, shape) in self.key_shapes.iter().enumerate() {
            if fused_bits & (1 << slot) == 0 && lit & (1 << slot) != 0 {
                let (scale, rim_lit) = (self.scale, self.theme.rim_lit);
                if let Some(sprite) = self
                    .layers
                    .sprite(SpriteId::Rim(slot), || rim_sprite(shape, rim_lit, scale))
                {
                    blit(pixmap, sprite);
                }
            }
        }
        for (i, shape) in self.extra_shapes.iter().enumerate() {
            if lit & Keyboard::extra_bit(&self.layout, i) != 0 {
                let (scale, rim_lit) = (self.scale, self.theme.rim_lit);
                if let Some(sprite) = self
                    .layers
                    .sprite(SpriteId::RimExtra(i), || rim_sprite(shape, rim_lit, scale))
                {
                    blit(pixmap, sprite);
                }
            }
        }
        // The fused shapes, rims and all, on a layer of their own with every unlit key cut out
        // of it, so a connector between the pieces of a group runs under the keys it crosses
        // and shows only in the gaps between them
        if let Some(bounds) = fused
            .iter()
            .map(|shape| shape.path.bounds())
            .reduce(|a, b| {
                tiny_skia::Rect::from_ltrb(
                    a.left().min(b.left()),
                    a.top().min(b.top()),
                    a.right().max(b.right()),
                    a.bottom().max(b.bottom()),
                )
                .unwrap_or(a)
            })
        {
            let scale = self.scale;
            let unlit: Vec<&Path> = self
                .key_shapes
                .iter()
                .enumerate()
                .filter(|&(slot, _)| lit & (1 << slot) == 0)
                .map(|(_, shape)| shape)
                .chain(
                    self.extra_shapes
                        .iter()
                        .enumerate()
                        .filter(|&(i, _)| lit & Keyboard::extra_bit(&self.layout, i) == 0)
                        .map(|(_, shape)| shape),
                )
                .collect();
            let layer = make_sprite(bounds, RIM.mul_add(scale, 2.0), |layer, dx, dy| {
                let moved = |path: &Path| path.clone().transform(Transform::from_translate(dx, dy));
                for shape in &fused {
                    if let Some(path) = moved(&shape.path) {
                        rim(layer, &path, self.theme.rim_lit, scale);
                    }
                }
                for shape in &fused {
                    let (accent, held) = fused_look(shape);
                    if let Some(path) = moved(&shape.path) {
                        fill(
                            layer,
                            &path,
                            if held {
                                accent
                            } else {
                                with_alpha(accent, 150)
                            },
                        );
                    }
                }
                let cut = Paint {
                    blend_mode: BlendMode::Clear,
                    anti_alias: true,
                    ..Paint::default()
                };
                // and the rim's width round each, where the key's own rim goes
                let edge = Stroke {
                    width: RIM * 2.0 * scale,
                    ..Stroke::default()
                };
                for path in unlit.iter().filter_map(|path| moved(path)) {
                    layer.fill_path(&path, &cut, FillRule::Winding, Transform::identity(), None);
                    layer.stroke_path(&path, &cut, &edge, Transform::identity(), None);
                }
            });
            if let Some(layer) = layer {
                blit(pixmap, &layer);
            }
        }
        for (slot, shape) in self.key_shapes.iter().enumerate() {
            let bit = 1u32 << slot;
            if relabelled_bits & bit != 0 {
                continue; // the fused shape's own label is drawn below
            }
            let accent = self.theme.accent(Keyboard::group(slot));
            // Held keys full strength; keys already let go but still in the stroke dimmer,
            // so you can watch the stroke build up
            let label_color = if fused_bits & bit != 0 {
                self.theme.label_lit // on the fused shape, already filled
            } else if snapshot.held & bit != 0 {
                fill(pixmap, shape, accent);
                self.theme.label_lit
            } else if (snapshot.chord | hint) & bit != 0 {
                fill(pixmap, shape, with_alpha(accent, 150));
                self.theme.label_lit
            } else {
                // At rest: laid down as it was drawn the first time, letter and all
                let (labels, theme, scale) = (&mut self.labels, &self.theme, self.scale);
                let (rect, label) = (keyboard.keys[slot], Keyboard::label(&self.layout, slot));
                if let Some(sprite) = self.layers.sprite(SpriteId::Key(slot), || {
                    rest_sprite(shape, rect, label, labels, theme, scale)
                }) {
                    blit(pixmap, sprite);
                }
                continue;
            };

            let rect = keyboard.keys[slot];
            let label = Keyboard::label(&self.layout, slot);
            let glyph_width = self.labels.get(label).advance;
            let baseline = rect.y + self.labels.ascent().mul_add(0.72, rect.h) / 2.0;
            draw_char(
                pixmap,
                &mut self.labels,
                label,
                rect.x + (rect.w - glyph_width) / 2.0,
                baseline,
                label_color,
                self.scale,
            );
        }

        // A fused shape's label, centred on it
        for shape in &fused {
            let MergeShape { merge, center, .. } = shape;
            let Some(text) = &merge.label else {
                continue;
            };
            let width: f32 = text.chars().map(|ch| self.labels.get(ch).advance).sum();
            let baseline = self.labels.ascent().mul_add(0.36, center.1);
            let mut x = center.0 - width / 2.0;
            for ch in text.chars() {
                let advance = self.labels.get(ch).advance;
                draw_char(
                    pixmap,
                    &mut self.labels,
                    ch,
                    x,
                    baseline,
                    self.theme.label_lit,
                    self.scale,
                );
                x += advance;
            }
        }

        // Keys beyond the standard 23 (currently just the join key): no physical slot of
        // their own, so each gets its own badge, lit the same way a key is.
        for (i, shape) in self.extra_shapes.iter().enumerate() {
            let accent = self.theme.accent(self.extra_group(i));
            let bit = Keyboard::extra_bit(&self.layout, i);
            let label_color = if snapshot.held & bit != 0 {
                fill(pixmap, shape, accent);
                self.theme.label_lit
            } else if (snapshot.chord | hint) & bit != 0 {
                fill(pixmap, shape, with_alpha(accent, 150));
                self.theme.label_lit
            } else {
                let (labels, theme, scale) = (&mut self.labels, &self.theme, self.scale);
                let (rect, label) = (keyboard.extra[i], Keyboard::extra_label(&self.layout, i));
                if let Some(sprite) = self.layers.sprite(SpriteId::Extra(i), || {
                    rest_sprite(shape, rect, label, labels, theme, scale)
                }) {
                    blit(pixmap, sprite);
                }
                continue;
            };

            let rect = keyboard.extra[i];
            let label = Keyboard::extra_label(&self.layout, i);
            let glyph_width = self.labels.get(label).advance;
            let baseline = rect.y + self.labels.ascent().mul_add(0.72, rect.h) / 2.0;
            draw_char(
                pixmap,
                &mut self.labels,
                label,
                rect.x + (rect.w - glyph_width) / 2.0,
                baseline,
                label_color,
                self.scale,
            );
        }
    }

    /// A stroke still being pressed, as the tape's newest line, ahead of the finished ones, so
    /// the keys appear on the tape as they go down instead of waiting for the stroke to
    /// complete. Its text, dimmed, is the daemon's preview of what letting go would type
    /// (`preview`), once it has one for exactly these keys.
    fn live_entry(&self, snapshot: &OverlaySnapshot) -> Option<TapeEntry> {
        let preview = snapshot
            .preview
            .as_ref()
            .filter(|preview| self.config.preview && preview.chord == snapshot.chord);
        // A `{:tape:peek}` held is going on no tape: no live line for it, so the tape it shows
        // is only what was written
        (snapshot.chord != 0 && !snapshot.tape_peek).then(|| TapeEntry {
            seq: 0,
            stroke: snapshot.chord,
            text: preview
                .map(|p| match (snapshot.outline, p.kind) {
                    // What it resolves to, as the tape writes it once the stroke is sent
                    (Some(_), PreviewKind::Unmatched) => "=> (none)".to_owned(),
                    (Some(_), _) => format!("{} {}", erasure::RESOLVES, p.shown()),
                    (None, _) => p.shown().to_owned(),
                })
                .unwrap_or_default(),
            unmatched: snapshot.outline.is_none()
                && preview.is_some_and(|p| p.kind == PreviewKind::Unmatched),
            repeats: 0,
            transparent: false,
            gone: Vec::new(),
            read: preview.is_some_and(|p| p.read),
            split: preview.and_then(|p| p.split.clone()),
            outline: snapshot.outline,
        })
    }

    /// How many lines a tape entry's text wraps to (at least one).
    fn entry_lines(&mut self, entry: &TapeEntry) -> usize {
        let room = self.words_right - self.words_left;
        let text = Self::tape_entry_text(entry, &self.config.tape_read_marker);
        wrap_text(&mut self.words, &text, room).len().max(1)
    }

    /// What the background is made of, as one number: when it is the same, the same picture
    /// comes out. The finished lines that can show (the newest `tape_lines`, every one takes
    /// at least a line), where the live line's height puts them, and the notation.
    fn background_fingerprint(
        &self,
        snapshot: &OverlaySnapshot,
        tape_shown: bool,
        live_lines: usize,
    ) -> u64 {
        let mut hasher = FxHasher::default();
        self.layers.epoch.hash(&mut hasher);
        tape_shown.hash(&mut hasher);
        if tape_shown {
            live_lines.hash(&mut hasher);
            for entry in snapshot
                .tape
                .iter()
                .rev()
                .filter(|entry| self.config.tape_transparent || !entry.transparent)
                .take(self.tape_lines)
            {
                entry.seq.hash(&mut hasher);
                entry.stroke.hash(&mut hasher);
                entry.text.hash(&mut hasher);
                entry.unmatched.hash(&mut hasher);
                entry.repeats.hash(&mut hasher);
                entry.transparent.hash(&mut hasher);
                entry.gone.hash(&mut hasher);
                entry.read.hash(&mut hasher);
                entry.split.hash(&mut hasher);
                entry.outline.hash(&mut hasher);
            }
        }
        hasher.finish()
    }

    /// The finished tape lines, bottom-up, leaving room for a live line of `live_lines`. A line
    /// that would only partly fit is left off entirely, so the ones shown get their full text.
    fn draw_finished_tape(
        &mut self,
        snapshot: &OverlaySnapshot,
        live_lines: usize,
        pixmap: &mut PixmapMut,
    ) {
        let budget = self.tape_lines;
        // Centre the smaller stroke letters and the words on one baseline within the line
        let baseline_in_line =
            (self.line_height - self.words.line_height()) / 2.0 + self.words.ascent();
        // Newest first, bottom of the tape up: how many wrapped lines each entry's own text
        // needs, stopping once the panel's line budget is used up rather than ever truncating
        // a long entry's text with an ellipsis.
        let mut planned = Vec::new();
        let mut used = live_lines;
        let transparent_shown = self.config.tape_transparent;
        let shown = snapshot
            .tape
            .iter()
            .rev()
            .filter(|entry| transparent_shown || !entry.transparent);
        for entry in shown {
            let text_lines = self.entry_lines(entry);
            if used + text_lines > budget {
                break;
            }
            planned.push((entry, text_lines));
            used += text_lines;
        }

        let mut row_top = (used as f32).mul_add(-self.line_height, self.tape_bottom);
        // `planned` is newest first; reversed, this walks oldest (top of the drawn block) to
        // newest (bottom). The fade is by distance up from the newest line, over the tape's
        // whole length (`budget` lines), so it is one smooth ramp: a short tape sits at the
        // bottom and barely fades at all, a full one reaches the floor only at its very top.
        // An entry that wraps takes the strength of its bottom line.
        let mut lines_above = 0usize;
        for (entry, text_lines) in planned.iter().rev() {
            let from_bottom = used - lines_above - text_lines;
            let fade = line_fade(
                from_bottom,
                budget,
                self.config.tape_fade,
                self.config.tape_fade_lines,
            );
            // A transparent stroke is not part of the text: it reads dimmer than its neighbours
            let fade = if entry.transparent {
                fade * TRANSPARENT_DIM
            } else {
                fade
            };
            self.draw_tape_line(pixmap, entry, row_top + baseline_in_line, fade);
            row_top = (*text_lines as f32).mul_add(self.line_height, row_top);
            lines_above += text_lines;
        }
    }

    /// The stroke being pressed, on the bottom lines of the tape. Nothing at all when even it
    /// alone would not fit.
    fn draw_live_line(&mut self, live: &TapeEntry, lines: usize, pixmap: &mut PixmapMut) {
        let budget = self.tape_lines;
        if lines > budget {
            return;
        }
        let baseline_in_line =
            (self.line_height - self.words.line_height()) / 2.0 + self.words.ascent();
        let row_top = (lines as f32).mul_add(-self.line_height, self.tape_bottom);
        let fade = line_fade(
            0,
            budget,
            self.config.tape_fade,
            self.config.tape_fade_lines,
        );
        self.draw_tape_line(pixmap, live, row_top + baseline_in_line, fade);
    }

    /// The text a tape entry's own line shows: "?" for a stroke that matched nothing, its
    /// translated text otherwise, after a count (`x3`) for a stroke held down to repeat.
    fn tape_entry_text(entry: &TapeEntry, marker: &str) -> String {
        Self::tape_entry_runs(entry, marker)
            .into_iter()
            .map(|(text, _)| text)
            .collect()
    }

    /// [`Self::tape_entry_text`] as runs in their ink: the `-N` counts grey, and what later
    /// strokes took back (an undo, a correction, a late reading) grey, so the text in full
    /// colour is what is on screen. A miss's `?` goes grey once all it typed was taken back.
    fn tape_entry_runs(entry: &TapeEntry, marker: &str) -> Vec<(String, Ink)> {
        // An outline mode's line says only what the stroke resolves to: the notation the mode
        // typed is the stroke written on the left, and drawn again here it would be a repeat
        if entry.outline.is_some() {
            let note = if entry.seq == 0 {
                Some(entry.text.as_str())
            } else {
                erasure::resolution(erasure::split(entry.output()).1)
            };
            return note
                .filter(|note| !note.is_empty())
                .map(|note| vec![(note.to_owned(), Ink::Resolved)])
                .unwrap_or_default();
        }
        // The live line's text is a preview, already as it reads, not a tape description
        if entry.seq == 0 {
            let mut runs = Vec::new();
            if !entry.text.is_empty() {
                if entry.read && !marker.is_empty() {
                    runs.push((format!("{marker} "), Ink::Normal));
                }
                runs.push((entry.text.clone(), Ink::Normal));
            }
            return runs;
        }
        let pieces = erasure::pieces(entry.output());
        let typed = erasure::typed_len(&pieces);
        let alive = erasure::alive_from_gone(&entry.gone, typed);
        let mut runs = if entry.unmatched {
            let undone = typed > 0 && alive.iter().all(|alive| !alive);
            vec![("?".to_owned(), if undone { Ink::Gone } else { Ink::Normal })]
        } else {
            erasure::runs(&pieces, &alive, false)
        };
        // What would have written it in fewer strokes (`2>EU/WAUPBT`), a note after the text
        let (_, tail) = erasure::split(entry.output());
        if erasure::is_hint(tail) {
            runs.push((tail.trim_end().to_owned(), Ink::Hint));
        } else if let Some(resolved) = erasure::resolution(tail) {
            runs.push(("  ".to_owned(), Ink::Normal));
            runs.push((resolved.to_owned(), Ink::Resolved));
        }
        // A stroke held down repeats: one line with a count, not a line for each
        if entry.repeats > 0 {
            runs.insert(0, (format!("x{} ", entry.repeats + 1), Ink::Normal));
        }
        // A plugin's reading carries the marker first, so it shows even in the usual colour
        if entry.read && !marker.is_empty() {
            runs.insert(0, (format!("{marker} "), Ink::Normal));
        }
        runs
    }

    /// The colour group of the `index`th extra key: what `extra_colors` says, `Misc` otherwise.
    fn extra_group(&self, index: usize) -> KeyGroup {
        let name = Keyboard::extra_label(&self.layout, index).to_string();
        match self.config.extra_colors.get(&name) {
            None | Some(KeyColor::Misc) => KeyGroup::Misc,
            Some(KeyColor::Left) => KeyGroup::LeftHand,
            Some(KeyColor::Vowel) => KeyGroup::Vowel,
            Some(KeyColor::Right) => KeyGroup::RightHand,
        }
    }

    /// The keys of a stroke as a run to read, not a grid: extra keys first, then the standard
    /// keys in stroke order, each in its part of the keyboard's colour, with a `-` only where the
    /// right hand could not otherwise be told from the left. Keys one finger plays together carry
    /// the same pair number so they can be underlined as one. This is how every stroke is drawn
    /// anywhere in the overlay: the tape and the lookup alike.
    fn stroke_run(&self, stroke: u32) -> Run {
        self.stroke_run_split(stroke, None)
    }

    /// The tape underline group of a standard slot: its own, or for the number key drawn over
    /// half of a standard key (`"#": SplitKey(..)`) with none of its own, that key's group.
    fn slot_pair(&self, slot: usize) -> Option<u32> {
        self.layout.key_group(slot).or_else(|| {
            let (over, _) = self
                .keyboard
                .as_ref()?
                .number_split
                .filter(|_| slot == self.layout.number_slot())?;
            Some(
                self.layout
                    .key_group(over)
                    .unwrap_or(SPLIT_GROUP_BASE + over as u32),
            )
        })
    }

    /// [`Self::stroke_run`] for a stroke whose hands split as `split` says (see
    /// [`crate::steno::notation::Split`]). With a theory notation the stroke is its written
    /// pieces: each piece in the colour of its first key, a piece standing for several keys
    /// underlined as one; a single key keeps its pair. Without one, `split` changes nothing.
    fn stroke_run_split(&self, stroke: u32, split: Option<&[u32]>) -> Run {
        self.stroke_run_as(stroke, split, false)
    }

    /// [`Self::stroke_run_split`], or with `keys` the stroke's own keys, the theory's notation
    /// left out of it.
    fn stroke_run_as(&self, stroke: u32, split: Option<&[u32]>, keys: bool) -> Run {
        if let Some(notation) = self.notation.as_ref().filter(|_| !keys) {
            return self.notation_run(notation, stroke, split);
        }
        let mut run = Vec::new();
        let splits = self.keyboard.as_ref().map(|k| &k.splits);
        for index in 0..self.layout.extra_keys().len() {
            if stroke & Keyboard::extra_bit(&self.layout, index) == 0 {
                continue;
            }
            // An extra key's own group if the config gave it one; otherwise, one sharing a slot
            // with a standard key (the join key over `S-`) is in that slot's group
            let pair = self
                .layout
                .key_group(self.layout.extra_start() + index)
                .or_else(|| {
                    splits
                        .and_then(|s| s.get(index).copied().flatten())
                        .map(|(slot, _)| {
                            self.layout
                                .key_group(slot)
                                .unwrap_or(SPLIT_GROUP_BASE + slot as u32)
                        })
                });
            run.push(RunKey {
                ch: Keyboard::extra_label(&self.layout, index),
                color: self.theme.accent(self.extra_group(index)),
                pair,
            });
        }
        let number_slot = self.layout.number_slot();
        let present: Vec<usize> = (0..number_slot)
            .filter(|slot| stroke & (1 << slot) != 0)
            .collect();
        let dash = self.tape_needs_dash(&present);
        let mut dashed = false;
        for slot in std::iter::once(number_slot).chain(0..number_slot) {
            if stroke & (1 << slot) == 0 {
                continue;
            }
            if dash && !dashed && (12..number_slot).contains(&slot) {
                run.push(RunKey {
                    ch: '-',
                    color: self.theme.strokes,
                    pair: None,
                });
                dashed = true;
            }
            run.push(RunKey {
                ch: Keyboard::label(&self.layout, slot),
                color: self.theme.accent(Keyboard::group(slot)),
                pair: self.slot_pair(slot),
            });
        }
        run
    }

    /// A stroke as the theory notation writes it (see [`Self::stroke_run_split`]).
    fn notation_run(&self, notation: &Notation, stroke: u32, split: Option<&[u32]>) -> Run {
        let extra_start = self.layout.extra_start();
        let number_slot = self.layout.number_slot();
        let mut run = Vec::new();
        for piece in notation.render_stroke_pieces_split(stroke, split) {
            if piece.keys == 0 {
                run.extend(piece.text.chars().map(|ch| RunKey {
                    ch,
                    color: self.theme.strokes,
                    pair: None,
                }));
                continue;
            }
            let slot = piece.keys.trailing_zeros() as usize;
            let color = if slot >= extra_start {
                self.theme.accent(self.extra_group(slot - extra_start))
            } else if slot == number_slot {
                self.theme.accent(KeyGroup::Misc)
            } else {
                self.theme.accent(Keyboard::group(slot))
            };
            // Only raw key letters are underlined, by the finger that plays them: a piece written
            // as its keys' own letters is those keys; any other spelling (an alias, `V` for `SR`,
            // a vowel mark) stands for its keys and is never underlined, even beside a raw key
            // of the same finger
            let slots: Vec<usize> = (0..32).filter(|s| piece.keys & (1 << s) != 0).collect();
            let raw = piece.text.chars().count() == slots.len()
                && piece
                    .text
                    .chars()
                    .zip(&slots)
                    .all(|(ch, &s)| self.layout.key_at(s).is_some_and(|key| key.char == ch));
            run.extend(piece.text.chars().enumerate().map(|(i, ch)| RunKey {
                ch,
                color,
                pair: if raw { self.slot_pair(slots[i]) } else { None },
            }));
        }
        run
    }

    /// An outline written as text (`KAPBD/EUD`, or a phrase's `EU / WAUPBT / TO`) as units of
    /// strokes: one unit per word, split on the spaced slashes, its strokes on the bare ones.
    /// `None` when it is not steno at all (a raw row), which is then drawn as plain text.
    fn outline_units(&self, outline: &str) -> Option<Vec<Unit>> {
        if let Some(notation) = &self.notation {
            return Some(
                self.outline_splits(outline)?
                    .into_iter()
                    .map(|word| {
                        word.into_iter()
                            .map(|(s, split)| self.notation_run(notation, s, split.as_deref()))
                            .collect()
                    })
                    .collect(),
            );
        }
        outline
            .split(" / ")
            .map(|group| {
                self.layout
                    .parse_strokes_trimmed(group)
                    .map(|strokes| strokes.iter().map(|&s| self.stroke_run(s)).collect())
            })
            .collect()
    }

    /// An outline written as text in the theory notation, as each word's strokes and the split
    /// each is written with (its word's own entry's, else none): what [`Self::outline_units`]
    /// writes and the keyboard groups a lookup's stroke by. `None` with no notation, or when it
    /// is not steno.
    fn outline_splits(&self, outline: &str) -> Option<Vec<Vec<SplitStroke>>> {
        let notation = self.notation.as_ref()?;
        outline
            .split(" / ")
            .map(|group| {
                let strokes = notation.parse_strokes_trimmed(group)?;
                let split = notation.outline_split(&strokes);
                Some(
                    strokes
                        .iter()
                        .enumerate()
                        .map(|(i, &s)| (s, split.as_ref().and_then(|split| split.get(i).cloned())))
                        .collect(),
                )
            })
            .collect()
    }

    /// The glyphs strokes are drawn with at size `tier` of [`STROKE_TIERS`] (0 is full size)
    fn stroke_glyphs(&mut self, tier: usize) -> &mut GlyphCache {
        &mut self.stroke_tiers[tier]
    }

    /// The largest size of letters `line` fits `max` wide in; the smallest fits a stroke of every key
    fn fit_tier(&mut self, line: &[Unit], max: f32) -> usize {
        let last = self.last_tier();
        (0..=last)
            .find(|&t| self.line_width(line, t) <= max)
            .unwrap_or(last)
    }

    /// The smallest size of the strokes' letters
    const fn last_tier(&self) -> usize {
        self.stroke_tiers.len() - 1
    }

    /// How wide a stroke is, in physical px
    fn run_width(&mut self, run: &[RunKey], tier: usize) -> f32 {
        let glyphs = self.stroke_glyphs(tier);
        run.iter()
            .map(|key| glyphs.get(key.ch).advance * (1.0 + SLOT_GAP))
            .sum()
    }

    /// Space on each side of the rule between two strokes of a word, and the rule's thickness
    fn rule_space(&self) -> f32 {
        (self.stroke_px * RULE_SPACE).round()
    }

    fn rule_thickness(&self) -> f32 {
        (self.stroke_px * RULE_THICKNESS).max(self.scale).round()
    }

    fn group_space(&self) -> f32 {
        (self.stroke_px * GROUP_SPACE).round()
    }

    /// How wide one word's outline is: its strokes with a rule between each pair
    fn unit_width(&mut self, unit: &[Run], tier: usize) -> f32 {
        let between = 2.0f32.mul_add(self.rule_space(), self.rule_thickness());
        let mut width = unit.len().saturating_sub(1) as f32 * between;
        for run in unit {
            width += self.run_width(run, tier);
        }
        width
    }

    /// How wide a line of outlines is: its words' outlines with a wider gap between words
    fn line_width(&mut self, line: &[Unit], tier: usize) -> f32 {
        let mut width = line.len().saturating_sub(1) as f32 * self.group_space();
        for unit in line {
            width += self.unit_width(unit, tier);
        }
        width
    }

    /// Draw one stroke with its left edge at `x` and return how far it advanced: coloured
    /// letters, and one line under each pair of keys one finger plays together.
    #[allow(clippy::too_many_arguments)]
    fn draw_run(
        &mut self,
        pixmap: &mut PixmapMut,
        run: &[RunKey],
        x: f32,
        baseline: f32,
        fade: f32,
        squeeze: f32,
        tier: usize,
    ) -> f32 {
        let gap = 1.0 + SLOT_GAP;
        let px = self.stroke_tiers[tier].pixel_size();
        let scale = self.scale;
        let thickness = (px * 0.09).max(scale).round();
        let underline_y = baseline + (px * 0.12).round();
        let mut at = x;
        let mut span_start: Option<f32> = None;
        for (i, key) in run.iter().enumerate() {
            let glyph_advance = self.stroke_glyphs(tier).get(key.ch).advance;
            let advance = glyph_advance * gap * squeeze;
            draw_char(
                pixmap,
                self.stroke_glyphs(tier),
                key.ch,
                at + glyph_advance.mul_add(-squeeze, advance) / 2.0,
                baseline,
                fade_color(key.color, fade),
                scale,
            );
            // Two neighbours with the same pair number are one finger's pair: one line under both
            let next_same = run.get(i + 1).and_then(|n| n.pair) == key.pair && key.pair.is_some();
            match (key.pair, span_start) {
                (Some(_), None) if next_same => span_start = Some(at),
                (Some(_), Some(from)) if !next_same => {
                    if let Some(rect) = tiny_skia::Rect::from_xywh(
                        from,
                        underline_y,
                        at + advance - from,
                        thickness,
                    ) {
                        fill(
                            pixmap,
                            &PathBuilder::from_rect(rect),
                            fade_color(key.color, fade),
                        );
                    }
                    span_start = None;
                }
                _ => {}
            }
            at += advance;
        }
        at - x
    }

    /// Draw a line of outlines with its right edge at `right`, fitting `max` wide: in the largest
    /// size of letters it fits in, and only then squeezed. `first` is the number of
    /// strokes of the row drawn on earlier lines and `current` the one stroke lit while an outline
    /// is playing (the rest dimmed to [`anim::DIM`]); `None` lights them all.
    #[allow(clippy::too_many_arguments)]
    fn draw_line(
        &mut self,
        pixmap: &mut PixmapMut,
        line: &[Unit],
        right: f32,
        max: f32,
        baseline: f32,
        fade: f32,
        first: usize,
        current: Option<usize>,
    ) {
        let tier = self.fit_tier(line, max);
        let natural = self.line_width(line, tier);
        // Whatever it takes: a stroke never runs past its paper into the words (only an outline
        // of several long strokes is squeezed at all, and `wrap_strokes` breaks those first)
        let squeeze = if natural > max && natural > 0.0 {
            max / natural
        } else {
            1.0
        };
        let (space, thickness) = (self.rule_space() * squeeze, self.rule_thickness());
        let group = self.group_space() * squeeze;
        let rule_height = (self.stroke_px * 0.7).round();
        let mut x = natural.mul_add(-squeeze, right);
        let mut index = first;
        let lit = |i: usize| current.is_none_or(|c| c == i);
        for (u, unit) in line.iter().enumerate() {
            if u > 0 {
                x += group;
            }
            for (k, run) in unit.iter().enumerate() {
                let strength = if lit(index) { fade } else { fade * anim::DIM };
                if k > 0 {
                    // the thin rule between two strokes of one word
                    x += space;
                    let rule_fade = if lit(index) || lit(index - 1) {
                        fade
                    } else {
                        fade * anim::DIM
                    };
                    if let Some(rect) = tiny_skia::Rect::from_xywh(
                        x,
                        baseline - rule_height,
                        thickness,
                        rule_height,
                    ) {
                        fill(
                            pixmap,
                            &PathBuilder::from_rect(rect),
                            fade_color(self.theme.strokes, rule_fade * 0.55),
                        );
                    }
                    x += thickness + space;
                }
                x += self.draw_run(pixmap, run, x, baseline, strength, squeeze, tier);
                index += 1;
            }
        }
    }

    /// Lay out one lookup row: its outline as lines of units and its words wrapped, paired word
    /// for word for a phrase. An outline that is not steno falls back to plain wrapped text.
    fn plan_row(&mut self, row: &LookupRow, outline_max: f32, words_max: f32) -> RowPlan {
        let paired = word_groups(&row.text, &row.outline);
        let Some(units) = self.outline_units(&row.outline) else {
            let plain = wrap_text(&mut self.strokes, &row.outline, outline_max);
            let text = wrap_text(&mut self.words, &row.text, words_max);
            let lines = plain.len().max(text.len()).max(1);
            return RowPlan {
                outline: Vec::new(),
                plain,
                text,
                paired: false,
                lines,
            };
        };
        if let Some((words, _)) = paired.filter(|(w, _)| w.len() == units.len()) {
            let (outline, text) = self.wrap_phrase(units, &words, outline_max, words_max);
            let lines = outline.len().max(1);
            return RowPlan {
                outline,
                plain: Vec::new(),
                text,
                paired: true,
                lines,
            };
        }
        // One word (or a raw row's strokes): its strokes wrap on their own; the words wrap on theirs
        let strokes: Vec<Run> = units.into_iter().flatten().collect();
        let outline = self.wrap_strokes(strokes, outline_max);
        let text = wrap_text(&mut self.words, &row.text, words_max);
        let lines = outline.len().max(text.len()).max(1);
        RowPlan {
            outline,
            plain: Vec::new(),
            text,
            paired: false,
            lines,
        }
    }

    /// Break one word's strokes over lines of at most `max`: a stroke is never split. A line is
    /// packed as far as the smaller letters and the least squeeze can make it fit (that is what
    /// [`Self::draw_line`] will draw it with), so `KAPBD/EUD` stays on one line and only an
    /// outline that really cannot fit breaks.
    fn wrap_strokes(&mut self, strokes: Vec<Run>, max: f32) -> Vec<Vec<Unit>> {
        let max = max / MIN_SQUEEZE;
        let between = 2.0f32.mul_add(self.rule_space(), self.rule_thickness());
        let mut lines: Vec<Vec<Unit>> = Vec::new();
        let mut line: Unit = Vec::new();
        let mut width = 0.0f32;
        for run in strokes {
            let last = self.last_tier();
            let w = self.run_width(&run, last);
            if !line.is_empty() && width + between + w > max {
                lines.push(vec![std::mem::take(&mut line)]);
                width = 0.0;
            }
            width += if line.is_empty() { w } else { between + w };
            line.push(run);
        }
        if !line.is_empty() || lines.is_empty() {
            lines.push(vec![line]);
        }
        lines
    }

    /// Break a phrase's words and their outlines over shared lines, word by word: a word only
    /// moves to a new line together with its own outline when either would overflow, so both
    /// columns always show the same words on the same line (see [`wrap_paired`], the text-only
    /// version of this).
    fn wrap_phrase(
        &mut self,
        units: Vec<Unit>,
        words: &[&str],
        outline_max: f32,
        words_max: f32,
    ) -> (Vec<Vec<Unit>>, Vec<String>) {
        let sep_words = self.words.measure(" ");
        let group = self.group_space();
        let mut outline_lines: Vec<Vec<Unit>> = Vec::new();
        let mut text_lines: Vec<String> = Vec::new();
        let mut outline_line: Vec<Unit> = Vec::new();
        let mut text_line = String::new();
        let (mut outline_width, mut text_width) = (0.0f32, 0.0f32);
        for (unit, &word) in units.into_iter().zip(words) {
            let unit_width = self.unit_width(&unit, 0);
            let word_width = self.words.measure(word);
            let next_outline = if outline_line.is_empty() {
                unit_width
            } else {
                outline_width + group + unit_width
            };
            let next_text = if text_line.is_empty() {
                word_width
            } else {
                text_width + sep_words + word_width
            };
            if !outline_line.is_empty() && (next_outline > outline_max || next_text > words_max) {
                outline_lines.push(std::mem::take(&mut outline_line));
                text_lines.push(std::mem::take(&mut text_line));
                outline_width = unit_width;
                text_width = word_width;
                outline_line.push(unit);
                text_line.push_str(word);
                continue;
            }
            if !text_line.is_empty() {
                text_line.push(' ');
            }
            text_line.push_str(word);
            outline_line.push(unit);
            outline_width = next_outline;
            text_width = next_text;
        }
        if !outline_line.is_empty() || outline_lines.is_empty() {
            outline_lines.push(outline_line);
            text_lines.push(text_line);
        }
        (outline_lines, text_lines)
    }

    /// Whether the stroke needs a `-`: no vowel or star, some right-hand key, and the bare letters
    /// in steno order would read as other keys (`-T` is a left `T`, `-PB` a left `P` then `B`;
    /// `-D` and `-F` are only ever right-hand keys).
    fn tape_needs_dash(&self, present: &[usize]) -> bool {
        let number_slot = self.layout.number_slot();
        if present.iter().any(|slot| (7..=11).contains(slot)) {
            return false;
        }
        if !present.iter().any(|slot| (12..number_slot).contains(slot)) {
            return false;
        }
        let mut next = 0;
        for &slot in present {
            let letter = Keyboard::label(&self.layout, slot);
            let Some(read) = (next..number_slot)
                .find(|&candidate| Keyboard::label(&self.layout, candidate) == letter)
            else {
                return true;
            };
            if read != slot {
                return true;
            }
            next = read + 1;
        }
        false
    }

    fn draw_tape_line(
        &mut self,
        pixmap: &mut PixmapMut,
        entry: &TapeEntry,
        baseline: f32,
        fade: f32,
    ) {
        // The stroke is a run of coloured letters, set flush against the words it spelt so the
        // eye goes straight from one to the other; a long stroke is set smaller and then
        // fitted to the paper (the same drawing the lookup uses for its outlines).
        // A line still being pressed has no entry yet: the stroke's own way, if the notation
        // writes it as a word of its own
        // (the split the keyboard groups it by too, see `Self::tape_split`). An outline mode that
        // writes the layout's own keys writes this stroke so: none of the theory's aliases
        let split = self.tape_split(entry);
        let run = self.stroke_run_as(entry.stroke, split.as_deref(), entry.outline == Some(true));
        if !run.is_empty() {
            let (right, max) = (self.paper_right, self.paper_right - self.paper_left);
            self.draw_line(pixmap, &[vec![run]], right, max, baseline, fade, 0, None);
        }

        let color = if entry.unmatched {
            self.theme.unmatched
        } else {
            self.theme.words
        };
        // A plugin's reading, not an entry: its own colour, if the config gives one
        let color = match self.config.tape_read_color {
            Some(read) if entry.read && !entry.unmatched => {
                let [r, g, b, a] = read;
                [
                    r,
                    g,
                    b,
                    (f32::from(a) * self.config.text_opacity.clamp(0.0, 1.0)).round() as u8,
                ]
            }
            _ => color,
        };
        // The live line's text is only a preview of what letting go would type: dimmed
        let fade = if entry.seq == 0 {
            fade * PREVIEW_DIM
        } else {
            fade
        };
        let (normal, gone, hint, resolved) = (
            fade_color(color, fade),
            fade_color(self.theme.gone, fade),
            fade_color(self.theme.hint, fade),
            fade_color(self.theme.resolved, fade),
        );
        let mut text = String::new();
        let mut colors = Vec::new();
        for (run, ink) in Self::tape_entry_runs(entry, &self.config.tape_read_marker) {
            let color = match ink {
                Ink::Normal => normal,
                Ink::Gone => gone,
                Ink::Hint => hint,
                Ink::Resolved => resolved,
            };
            colors.extend(run.chars().map(|_| color));
            text.push_str(&run);
        }
        let lines = wrap_text(
            &mut self.words,
            &text,
            (self.words_right - self.words_left).max(0.0),
        );
        draw_lines_colored(
            pixmap,
            &mut self.words,
            &lines,
            &colors,
            self.words_left,
            baseline,
            self.line_height,
            self.scale,
        );
    }
}

/// The top and bottom corner radii of a standard key's pad (the `#` bar excepted).
/// A stroke and the split it is written with (`None`: no split known, see
/// [`Notation::render_stroke_pieces_split`]).
type SplitStroke = (u32, Option<Vec<u32>>);

fn pad_radii(k: &Keyboard, slot: usize) -> (f32, f32) {
    let soft = k.keys[0].w * PAD_TOP_ROUND;
    let taken = k
        .splits
        .iter()
        .flatten()
        .chain(&k.number_split)
        .find(|(idx, _)| *idx == slot)
        .map(|(_, half)| *half);
    // An extra key or the number key took one half, so this slot is the other one
    let square_top = has_square_top(slot) || taken == Some(Half::Top);
    let square_bottom = has_square_bottom(slot) || taken == Some(Half::Bottom);
    (
        if square_top { 0.0 } else { soft },
        if square_bottom { 0.0 } else { f32::MAX },
    )
}

/// The top and bottom corner radii of a key drawn over `half` of `slot` (an extra key's
/// `SplitKey`, or the number key's): the top half soft on top and square where it meets the
/// bottom half; the bottom half square on top, keeping its slot's own end.
const fn half_radii(slot: usize, half: Half, soft: f32) -> (f32, f32) {
    match half {
        Half::Top => (soft, 0.0),
        Half::Bottom => (
            0.0,
            if has_square_bottom(slot) {
                0.0
            } else {
                f32::MAX
            },
        ),
    }
}

/// The fused shape of a group of keys drawn as one, or `None` when its keys cannot be joined.
fn group_shape(k: &Keyboard, merge: merge::Merge) -> Option<MergeShape> {
    let soft = k.keys[0].w * PAD_TOP_ROUND;
    let tol = k.keys[1].w * merge::NEIGHBOUR_GAP;
    let members: Vec<merge::Member> = merge
        .slots
        .iter()
        .map(|&slot| {
            let (top, bottom) = pad_radii(k, slot);
            merge::Member::new(k.keys[slot], top, bottom)
        })
        .collect();
    let corners = merge::outline(&members, tol, soft);
    let path = merge::path(&corners)?;
    Some(MergeShape {
        center: merge::label_spot(&members, &corners, tol),
        merge,
        path,
    })
}

/// The end of `text` that fits in `max` pixels, so the caret stays visible while a long query
/// is being typed. Drops characters from the front.
fn tail_that_fits<'a>(glyphs: &mut GlyphCache, text: &'a str, max: f32) -> &'a str {
    let mut rest = text;
    loop {
        if glyphs.measure(rest) <= max {
            return rest;
        }
        let mut chars = rest.chars();
        if chars.next().is_none() {
            return rest;
        }
        rest = chars.as_str();
    }
}

/// How strong a transparent stroke's tape line is next to an ordinary one.
const TRANSPARENT_DIM: f32 = 0.45;

/// How strong the preview on the live line is, against a finished line's text.
const PREVIEW_DIM: f32 = 0.5;

/// How strong a tape line is, by how many lines it is above the newest one (`0` is the newest)
/// on a tape of `lines` lines: full strength everywhere except the last `fading` lines at the
/// top, which fall in a straight line to `floor` at the topmost. The line just below those is
/// still full strength, so the fade is only a soft end to the tape and nothing else changes.
/// `floor` is clamped to 0..=1; 1.0, or `fading` of 0, turns the fade off.
fn line_fade(from_bottom: usize, lines: usize, floor: f32, fading: usize) -> f32 {
    let fading = fading.min(lines.saturating_sub(1));
    if fading == 0 {
        return 1.0;
    }
    let floor = floor.clamp(0.0, 1.0);
    // lines above the last full-strength one; `fading` of them is the top line
    let past = (from_bottom + 1 + fading).saturating_sub(lines);
    let t = (past as f32 / fading as f32).min(1.0);
    (1.0 - floor).mul_add(-t, 1.0)
}

fn with_alpha([r, g, b, a]: [u8; 4], alpha: u8) -> [u8; 4] {
    [r, g, b, ((u16::from(a) * u16::from(alpha)) / 255) as u8]
}

fn fade_color(color: [u8; 4], fade: f32) -> [u8; 4] {
    with_alpha(color, (fade.clamp(0.0, 1.0) * 255.0) as u8)
}

fn paint([r, g, b, a]: [u8; 4]) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color_rgba8(r, g, b, a);
    paint.anti_alias = true;
    paint
}

fn fill(pixmap: &mut PixmapMut, path: &Path, color: [u8; 4]) {
    pixmap.fill_path(
        path,
        &paint(color),
        FillRule::Winding,
        Transform::identity(),
        None,
    );
}

/// A crisp dark rim [`RIM`] logical px wide just outside `path`, and nothing inside it, so a
/// see-through key over it is not darkened at its edge. `pixmap` should be small (a sprite's):
/// the shape's mask is made at its size.
fn rim(pixmap: &mut PixmapMut, path: &Path, color: [u8; 4], scale: f32) {
    let Some(mut outside) = Mask::new(pixmap.width(), pixmap.height()) else {
        return;
    };
    outside.fill_path(path, FillRule::Winding, true, Transform::identity());
    outside.invert();
    let style = Stroke {
        width: RIM * 2.0 * scale,
        line_join: tiny_skia::LineJoin::Round,
        ..Stroke::default()
    };
    pixmap.stroke_path(
        path,
        &paint(color),
        &style,
        Transform::identity(),
        Some(&outside),
    );
}

fn stroke(pixmap: &mut PixmapMut, path: &Path, color: [u8; 4], style: &Stroke) {
    pixmap.stroke_path(path, &paint(color), style, Transform::identity(), None);
}

/// `shapes` (in physical px, `scale` of them per logical one) as rectangles `[x, y, width, height]`
/// in logical px: a logical pixel is in when the shapes cover the physical pixel at its centre.
/// Rows with the same runs merge into one rectangle, so a straight-sided key is one rectangle and
/// only its rounded ends take more.
fn shape_rects(shapes: &[&Path], scale: f32) -> Vec<[i32; 4]> {
    let Some(bounds) = shapes.iter().map(|path| path.bounds()).reduce(|a, b| {
        tiny_skia::Rect::from_ltrb(
            a.left().min(b.left()),
            a.top().min(b.top()),
            a.right().max(b.right()),
            a.bottom().max(b.bottom()),
        )
        .unwrap_or(a)
    }) else {
        return Vec::new();
    };
    let scale = scale.max(1.0);
    // Whole logical pixels round the shapes, and the physical ones under them
    let (left, top) = (
        (bounds.left() / scale).floor() as i32,
        (bounds.top() / scale).floor() as i32,
    );
    let (right, bottom) = (
        (bounds.right() / scale).ceil() as i32,
        (bounds.bottom() / scale).ceil() as i32,
    );
    let (columns, rows) = ((right - left).max(0), (bottom - top).max(0));
    let origin = (left as f32 * scale, top as f32 * scale);
    let size = (
        (columns as f32 * scale).ceil() as u32,
        (rows as f32 * scale).ceil() as u32,
    );
    let Some(mut mask) = Mask::new(size.0.max(1), size.1.max(1)) else {
        return Vec::new();
    };
    let shift = Transform::from_translate(-origin.0, -origin.1);
    for path in shapes {
        mask.fill_path(path, FillRule::Winding, true, shift);
    }
    let covered = |column: i32, row: i32| {
        let x = ((column as f32 + 0.5) * scale) as u32;
        let y = ((row as f32 + 0.5) * scale) as u32;
        x < size.0 && y < size.1 && mask.data()[(y * size.0 + x) as usize] >= 128
    };
    let mut rects = Vec::new();
    // The runs still growing downwards: (first column, past the last, first row)
    let mut open: Vec<(i32, i32, i32)> = Vec::new();
    for row in 0..=rows {
        let mut runs = Vec::new();
        if row < rows {
            let mut column = 0;
            while column < columns {
                if covered(column, row) {
                    let start = column;
                    while column < columns && covered(column, row) {
                        column += 1;
                    }
                    runs.push((start, column));
                } else {
                    column += 1;
                }
            }
        }
        open.retain(|&(x0, x1, y0)| {
            let goes_on = runs.contains(&(x0, x1));
            if !goes_on {
                rects.push([left + x0, top + y0, x1 - x0, row - y0]);
            }
            goes_on
        });
        for run in runs {
            if !open.iter().any(|&(x0, x1, _)| (x0, x1) == run) {
                open.push((run.0, run.1, row));
            }
        }
    }
    rects
}

/// Whether a key's bottom is square instead of a round end: the top-row finger keys, `TPH` and
/// `FPLTD`, which sit on the bottom-row key of their column.
const fn has_square_bottom(slot: usize) -> bool {
    matches!(slot, 1 | 3 | 5 | 12 | 14 | 16 | 18 | 20)
}

/// Whether a key's top is square instead of softened: the bottom-row finger keys, `KWR` and
/// `RBGSZ`, which sit under the top-row key of their column.
const fn has_square_top(slot: usize) -> bool {
    matches!(slot, 2 | 4 | 6 | 13 | 15 | 17 | 19 | 21)
}

/// A rectangle whose top corners have radius `top_radius` and bottom corners `bottom_radius`
/// (cubic approximation of quarter circles). Radii are clamped so they fit: half the width at
/// most, and the two together within the height. A radius of half the width on both ends
/// makes a pill.
fn rounded_rect(r: Rect, top_radius: f32, bottom_radius: f32) -> Option<Path> {
    const K: f32 = 0.552_284_8; // control point distance for a quarter circle
    let rt = top_radius.min(r.w / 2.0).min(r.h / 2.0);
    let rb = bottom_radius.min(r.w / 2.0).min(r.h - rt);
    let (ct, cb) = (rt * (1.0 - K), rb * (1.0 - K));
    let (left, top, right, bottom) = (r.x, r.y, r.x + r.w, r.y + r.h);
    let mut pb = PathBuilder::new();
    pb.move_to(left + rt, top);
    pb.line_to(right - rt, top);
    pb.cubic_to(right - ct, top, right, top + ct, right, top + rt);
    pb.line_to(right, bottom - rb);
    pb.cubic_to(right, bottom - cb, right - cb, bottom, right - rb, bottom);
    pb.line_to(left + rb, bottom);
    pb.cubic_to(left + cb, bottom, left, bottom - cb, left, bottom - rb);
    pb.line_to(left, top + rt);
    pb.cubic_to(left, top + ct, left + ct, top, left + rt, top);
    pb.close();
    pb.finish()
}

/// Draw `text` from `x`, stopping with an ellipsis before it would pass `right`.
///
/// Every letter lands on a whole pixel, and the pen moves by whole pixels (each advance
/// rounded), the way a hinted bitmap font is set. Letters at fractional positions put their
/// vertical stems across two pixel columns and look soft; whole-pixel positions keep them
/// sharp, at the cost of letter gaps that are off by up to half a pixel.
#[allow(clippy::too_many_arguments)]
fn draw_text_clipped(
    pixmap: &mut PixmapMut,
    glyphs: &mut GlyphCache,
    text: &str,
    x: f32,
    baseline: f32,
    right: f32,
    color: [u8; 4],
    scale: f32,
) {
    let mut x = x.round();
    let ellipsis = glyphs.get('…').advance.round();
    let width: f32 = text.chars().map(|c| glyphs.get(c).advance.round()).sum();
    let fits = width <= right - x;
    for c in text.chars() {
        let advance = glyphs.get(c).advance.round();
        if !fits && x + advance > right - ellipsis {
            draw_char(pixmap, glyphs, '…', x, baseline, color, scale);
            return;
        }
        draw_char(pixmap, glyphs, c, x, baseline, color, scale);
        x += advance;
    }
}

/// Split `text` into lines that each fit within `max_width`: broken at a space or a `/` (a
/// stroke outline's own separator) when one is available on the line so far, and mid-character
/// otherwise, for a single word or outline longer than `max_width` on its own
/// ("supercalifragilisticexpialidocious", a long multi-key stroke). Never truncates; the last
/// line holds whatever is left over, however wide.
fn wrap_text(glyphs: &mut GlyphCache, text: &str, max_width: f32) -> Vec<String> {
    // Pieces end right after a break opportunity, so they can be packed onto a line without
    // re-scanning for where it's safe to break.
    let mut pieces = Vec::new();
    let mut piece = String::new();
    for c in text.chars() {
        piece.push(c);
        if c == ' ' || c == '/' {
            pieces.push(std::mem::take(&mut piece));
        }
    }
    if !piece.is_empty() {
        pieces.push(piece);
    }

    let mut lines = Vec::new();
    let mut line = String::new();
    let mut width = 0.0f32;
    for piece in pieces {
        let piece_width = glyphs.measure(&piece);
        if width > 0.0 && width + piece_width > max_width {
            lines.push(std::mem::take(&mut line));
            width = 0.0;
        }
        if piece_width > max_width {
            // Doesn't fit on a line by itself either: the only break left is mid-character.
            for c in piece.chars() {
                let advance = glyphs.get(c).advance;
                if width > 0.0 && width + advance > max_width {
                    lines.push(std::mem::take(&mut line));
                    width = 0.0;
                }
                line.push(c);
                width += advance;
            }
            continue;
        }
        line.push_str(&piece);
        width += piece_width;
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }
    lines
}

/// Draw already-wrapped `lines` (from [`wrap_text`]), one below the other, `pitch` apart, so
/// lines wrapped some other way (such as
/// [`wrap_paired`]'s, broken on the same word boundaries as a companion column rather than on
/// this column's own width) can be drawn without wrapping the text over again, which would just
/// undo that pairing.
#[allow(clippy::too_many_arguments)]
fn draw_lines(
    pixmap: &mut PixmapMut,
    glyphs: &mut GlyphCache,
    lines: &[String],
    x: f32,
    baseline: f32,
    pitch: f32,
    color: [u8; 4],
    scale: f32,
) {
    for (i, line) in lines.iter().enumerate() {
        let mut cx = x.round();
        let line_baseline = pitch.mul_add(i as f32, baseline);
        for c in line.chars() {
            draw_char(pixmap, glyphs, c, cx, line_baseline, color, scale);
            cx += glyphs.get(c).advance.round();
        }
    }
}

/// [`draw_lines`] with a colour for each character of the lines, in order across them: the
/// tape's text, where what was taken back is grey.
#[allow(clippy::too_many_arguments)]
fn draw_lines_colored(
    pixmap: &mut PixmapMut,
    glyphs: &mut GlyphCache,
    lines: &[String],
    colors: &[[u8; 4]],
    x: f32,
    baseline: f32,
    pitch: f32,
    scale: f32,
) {
    let mut colors = colors.iter();
    for (i, line) in lines.iter().enumerate() {
        let mut cx = x.round();
        let line_baseline = pitch.mul_add(i as f32, baseline);
        for c in line.chars() {
            let color = colors.next().copied().unwrap_or([0; 4]);
            draw_char(pixmap, glyphs, c, cx, line_baseline, color, scale);
            cx += glyphs.get(c).advance.round();
        }
    }
}

/// Recover a phrase row's per-word correspondence between its outline and its text, if there is
/// one. [`crate::steno::reverse::display`] joins one stroke-group per word with `" / "`
/// (spaced), while a multi-stroke word's own strokes join with a bare `"/"` (no spaces) - so
/// splitting on `" / "` here can never land in the middle of one word's own outline, and lines
/// back up with `text`'s words split on a single space. `None` when the two don't actually line
/// up word for word: a single-word row (nothing to sync) or a raw-steno "what does this type"
/// row, whose text is the resulting phrase, not one word per stroke group.
fn word_groups<'a>(text: &'a str, outline: &'a str) -> Option<(Vec<&'a str>, Vec<&'a str>)> {
    let words: Vec<&str> = text.split(' ').collect();
    let strokes: Vec<&str> = outline.split(" / ").collect();
    (words.len() > 1 && words.len() == strokes.len()).then_some((words, strokes))
}

/// Draw one character, with its pen at `x` (rounded to a whole pixel, so it is sharp), with a
/// dark outline on light text so it reads over any wallpaper, a white window included.
fn draw_char(
    pixmap: &mut PixmapMut,
    glyphs: &mut GlyphCache,
    c: char,
    x: f32,
    baseline: f32,
    color: [u8; 4],
    scale: f32,
) {
    let tint = glyphs.halo_tint;
    let (glyph, pen) = glyphs.place(c, x.round());
    let (x0, y0) = (pen + glyph.left, baseline.round() as i32 + glyph.top);
    // Light text gets an outline: the glyph grown a pixel and softened, drawn once underneath. A
    // faint shadow alone vanishes over a white window; a solid ring does not, and over a dark
    // window it is invisible. Dark text, which is only ever on a lit key, gets none: the key is
    // its own background, and an outline there would only make it softer.
    let light = u32::from(color[0]) + u32::from(color[1]) + u32::from(color[2]) > 330;
    if light && !glyph.halo.is_empty() {
        let pad = glyphs::HALO_PAD as i32;
        let drop = scale.round().max(1.0) as i32;
        let [r, g, b] = tint;
        let shadow = [r, g, b, (u16::from(color[3]) * SHADOW_ALPHA / 255) as u8];
        blend_mask(
            pixmap,
            &glyph.halo,
            (
                glyph.width + 2 * glyphs::HALO_PAD,
                glyph.height + 2 * glyphs::HALO_PAD,
            ),
            (x0 - pad, y0 - pad + drop),
            shadow,
        );
    }
    blend_mask(
        pixmap,
        &glyph.mask,
        (glyph.width, glyph.height),
        (x0, y0),
        color,
    );
}

/// How dark the outline under light text is, out of 255, right next to the letter: nearly opaque,
/// so the letter keeps its edge over white. The mask already fades out from there.
const SHADOW_ALPHA: u16 = 175;

/// Composite a coverage mask `size` pixels big onto the pixmap at `(x0, y0)` (source-over,
/// premultiplied RGBA).
fn blend_mask(
    pixmap: &mut PixmapMut,
    mask: &[u8],
    (mask_width, mask_height): (u32, u32),
    (x0, y0): (i32, i32),
    [r, g, b, a]: [u8; 4],
) {
    let (width, height) = (pixmap.width() as i32, pixmap.height() as i32);
    let data = pixmap.data_mut();
    for gy in 0..mask_height as i32 {
        let py = y0 + gy;
        if py < 0 || py >= height {
            continue;
        }
        for gx in 0..mask_width as i32 {
            let px = x0 + gx;
            if px < 0 || px >= width {
                continue;
            }
            let coverage = u32::from(mask[(gy * mask_width as i32 + gx) as usize]);
            if coverage == 0 {
                continue;
            }
            let src_a = u32::from(a) * coverage / 255;
            let i = ((py * width + px) * 4) as usize;
            let inv = 255 - src_a;
            for (channel, value) in [r, g, b].into_iter().enumerate() {
                let src = u32::from(value) * src_a / 255;
                data[i + channel] = (src + u32::from(data[i + channel]) * inv / 255) as u8;
            }
            data[i + 3] = (src_a + u32::from(data[i + 3]) * inv / 255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_skia::Pixmap;

    /// A layout exactly like Plover's, plus a `+` "join" extra key - the shape any theory that
    /// wants one would build, not anything render.rs itself treats specially.
    fn test_layout_with_join() -> Layout {
        use crate::steno::layout::KeySpec;
        Layout::plover()
            .with_extra(KeySpec::new('+', "join"))
            .unwrap()
    }

    fn tape_entry(seq: u64, stroke: &str, text: &str) -> TapeEntry {
        TapeEntry {
            seq,
            stroke: crate::steno::layout::parse_stroke(stroke).unwrap(),
            text: text.into(),
            unmatched: text.is_empty(),
            repeats: 0,
            transparent: false,
            gone: Vec::new(),
            read: false,
            split: None,
            outline: None,
        }
    }

    #[test]
    fn a_key_blurs_as_its_own_shape_never_as_one_big_rectangle() {
        let renderer = Renderer::new(&OverlayConfig::default(), 2, 1080).unwrap();
        let rects = renderer.blur_rects();
        let keyboard = renderer.keyboard.as_ref().unwrap();
        let area = |rects: &[[i32; 4]]| rects.iter().map(|r| r[2] * r[3]).sum::<i32>();
        // In logical px: the keys' own area, within a pixel round each edge
        let keys: f32 = keyboard.keys.iter().map(|r| r.w * r.h).sum::<f32>() / 4.0;
        let blurred = area(rects) as f32;
        assert!(blurred < keys * 1.02, "{blurred} vs keys {keys}");
        assert!(blurred > keys * 0.8, "{blurred} vs keys {keys}");
        // Rectangles never overlap, and none spans the gap between two keys of a row
        for (i, a) in rects.iter().enumerate() {
            for b in &rects[i + 1..] {
                let apart = a[0] + a[2] <= b[0]
                    || b[0] + b[2] <= a[0]
                    || a[1] + a[3] <= b[1]
                    || b[1] + b[3] <= a[1];
                assert!(apart, "{a:?} overlaps {b:?}");
            }
        }
        // and none is wider than the widest key (the `#` bar)
        let widest = rects.iter().map(|r| r[2]).max().unwrap();
        let widest_key = keyboard.keys.iter().map(|r| r.w).fold(0.0, f32::max) / 2.0;
        assert!(
            widest as f32 <= widest_key + 1.0,
            "{widest} vs {widest_key}"
        );
        // A round end is a stack of rectangles narrowing towards its tip
        assert!(rects.len() > keyboard.keys.len() * 3, "{}", rects.len());
    }

    #[test]
    fn rectangles_follow_the_shape_at_one_logical_pixel() {
        let square = rounded_rect(
            Rect {
                x: 10.0,
                y: 20.0,
                w: 40.0,
                h: 30.0,
            },
            0.0,
            0.0,
        )
        .unwrap();
        // At scale 2 a 40x30 square at (10, 20) is 20x15 logical at (5, 10): one rectangle
        assert_eq!(shape_rects(&[&square], 2.0), vec![[5, 10, 20, 15]]);
        let pill = rounded_rect(
            Rect {
                x: 0.0,
                y: 0.0,
                w: 20.0,
                h: 40.0,
            },
            f32::MAX,
            f32::MAX,
        )
        .unwrap();
        let rects = shape_rects(&[&pill], 1.0);
        assert!(rects.len() > 4, "{rects:?}");
        let middle = rects
            .iter()
            .find(|r| r[1] <= 20 && r[1] + r[3] > 20)
            .unwrap();
        assert_eq!((middle[0], middle[2]), (0, 20), "full width in the middle");
        let tip = rects.iter().min_by_key(|r| r[1]).unwrap();
        assert!(tip[2] < 12, "narrow at the round end: {tip:?}");
        assert_eq!(shape_rects(&[], 1.0), Vec::<[i32; 4]>::new());
    }

    #[test]
    fn a_new_theme_redraws_the_keys_and_the_tape_in_its_colours() {
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 600).unwrap();
        let snapshot = OverlaySnapshot::default();
        let (width, height) = renderer.size();
        let mut pixels = Pixmap::new(width, height).unwrap();
        renderer.draw(&snapshot, &mut pixels.as_mut());
        let before = pixels.data().to_vec();
        let epoch = renderer.layers.epoch;
        let theme = Theme {
            key: [200, 30, 30, 200],
            shadow: [250, 250, 250],
            ..Theme::default()
        };
        renderer.set_theme(theme);
        assert!(renderer.layers.epoch > epoch, "the tape is drawn again");
        assert_eq!(renderer.labels.halo_tint, [250, 250, 250]);
        assert_eq!(
            renderer.theme.words[3],
            Theme::default().with_text_opacity(0.65).words[3],
            "the text keeps the configured opacity"
        );
        renderer.draw(&snapshot, &mut pixels.as_mut());
        assert_ne!(pixels.data(), &before[..], "the resting keys are repainted");
        // The same theme again changes nothing
        let epoch = renderer.layers.epoch;
        renderer.set_theme(theme);
        assert_eq!(renderer.layers.epoch, epoch);
    }

    #[test]
    fn long_text_wraps_onto_further_lines_instead_of_an_ellipsis() {
        let font = glyphs::load_font(None, glyphs::BOLD).unwrap();
        let mut glyphs = GlyphCache::new(font, 16.0);
        let width = glyphs.measure("supercalifragilistic");

        // A single unbroken word longer than the width is split mid-word, never truncated: it
        // all comes back out, across however many lines it takes, with no "…" anywhere.
        let lines = wrap_text(&mut glyphs, "supercalifragilisticexpialidocious", width);
        assert!(lines.len() > 1, "{lines:?}");
        assert_eq!(lines.concat(), "supercalifragilisticexpialidocious");
        assert!(lines.iter().all(|l| !l.contains('…')), "{lines:?}");

        // A phrase breaks at its spaces when a break is available there
        let lines = wrap_text(&mut glyphs, "tell me how to do this", width);
        assert!(lines.len() > 1, "{lines:?}");
        assert_eq!(
            lines
                .join(" ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
            "tell me how to do this"
        );

        // A stroke outline breaks at its own "/" separators the same way
        let lines = wrap_text(&mut glyphs, "KAPBD/TKEU/HRAOEUT/SRAOEUT", width);
        assert!(lines.len() > 1, "{lines:?}");
        assert_eq!(lines.concat(), "KAPBD/TKEU/HRAOEUT/SRAOEUT");
    }

    #[test]
    fn word_groups_pairs_up_a_phrase_but_not_a_single_word_or_raw_steno() {
        // A phrase: one stroke-group per word, lining up 1:1.
        assert_eq!(
            word_groups("I want to go", "EU / WAUPBT / TO / TKPWOE"),
            Some((
                vec!["I", "want", "to", "go"],
                vec!["EU", "WAUPBT", "TO", "TKPWOE"]
            ))
        );
        // A single word has nothing to sync against another word, even with a multi-stroke
        // outline (whose own strokes join with a bare "/", never " / ").
        assert_eq!(word_groups("candy", "KAPBD/TKEU"), None);
        // Raw steno resolving forward: the text is the resulting phrase, not one word per
        // stroke, so splitting it on spaces doesn't mean the same thing as the outline's groups.
        assert_eq!(word_groups("\u{2192} \"I want\"", "EU/WAUPBT"), None);
    }

    #[test]
    fn wrap_phrase_breaks_both_columns_on_the_same_words() {
        // A phrase long enough to wrap, where the outline column (short stroke groups) could fit
        // far more per line than the word column (real English words): independently wrapping
        // each on its own width put a different number of words on "line 1" of each column.
        // Pairing them must always agree on the split.
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        let words = [
            "I", "want", "to", "go", "to", "the", "store", "and", "buy", "cookies",
        ];
        let outline = "EU / WAUPBT / TO / TKPWOE / TO / -T / STOR / APBD / PWEU / KAOBG/KEUS";
        let units = renderer.outline_units(outline).unwrap();
        assert_eq!(units.len(), words.len());

        // Wide enough for every outline on one line; only wide enough for about 4 words.
        let outline_max = renderer.line_width(&units, 0) + 1.0;
        let words_max = 3.0f32.mul_add(
            renderer.words.measure(" "),
            4.0 * renderer.words.measure("store"),
        );
        let (outline_lines, text_lines) =
            renderer.wrap_phrase(units, &words, outline_max, words_max);

        assert_eq!(
            outline_lines.len(),
            text_lines.len(),
            "paired columns must always break into the same number of lines: {text_lines:?}"
        );
        assert!(text_lines.len() > 1, "the words should have wrapped");
        for (outline_line, text_line) in outline_lines.iter().zip(&text_lines) {
            assert_eq!(
                outline_line.len(),
                text_line.split(' ').count(),
                "line {text_line:?} has a different number of words than its outline"
            );
        }
        // Every word (and every outline) still shows up exactly once, in order.
        assert_eq!(text_lines.join(" "), words.join(" "));
        assert_eq!(
            outline_lines.iter().map(Vec::len).sum::<usize>(),
            words.len()
        );
    }

    #[test]
    fn a_long_word_on_the_tape_wraps_instead_of_showing_an_ellipsis() {
        let config = OverlayConfig::default();
        let mut renderer = Renderer::new(&config, 1, 900).unwrap();
        let (w, h) = renderer.size();
        let mut pixmap = Pixmap::new(w, h).unwrap();

        let words_left = renderer.words_left;
        let words_right = renderer.words_right;
        let line_height = renderer.line_height;
        let tape_bottom = renderer.tape_bottom;

        let long_word = "supercalifragilisticexpialidocious";
        let mut snapshot = OverlaySnapshot {
            layer: Some("steno".into()),
            ..OverlaySnapshot::default()
        };
        snapshot.tape.push_back(tape_entry(1, "KAT", long_word));
        renderer.draw(&snapshot, &mut pixmap.as_mut());

        // The newest (only) entry's text, were it a single clipped line, would draw somewhere
        // on the bottom-most tape row and nowhere else; wrapped, it also lights pixels on the
        // row above that one.
        let lit_in_row = |pixmap: &Pixmap, row_top: f32| {
            let y0 = (row_top).max(0.0) as u32;
            let y1 = ((row_top + line_height).ceil() as u32).min(h);
            let x0 = words_left.max(0.0) as u32;
            let x1 = (words_right.ceil() as u32).min(w);
            (y0..y1)
                .flat_map(|py| (x0..x1).map(move |px| (px, py)))
                .filter_map(|(px, py)| pixmap.pixel(px, py))
                .any(|p| p.alpha() > 0)
        };
        let newest_row_top = tape_bottom - line_height;
        let row_above_top = newest_row_top - line_height;
        assert!(
            lit_in_row(&pixmap, newest_row_top),
            "the first line of the long word should draw on the newest tape row"
        );
        assert!(
            lit_in_row(&pixmap, row_above_top),
            "a word too long for one line should continue onto the row above, not be cut off"
        );
    }

    #[test]
    fn a_frame_draws_without_wayland_and_lights_held_keys() {
        let config = OverlayConfig::default();
        let mut renderer = Renderer::new(&config, 1, 900).unwrap();
        let (w, h) = renderer.size();
        assert_eq!((w, h), (config.width, 900));
        let mut pixmap = Pixmap::new(w, h).unwrap();
        let mut snapshot = OverlaySnapshot {
            layer: Some("steno".into()),
            held: 1 << 1, // T-
            chord: 1 << 1,
            ..OverlaySnapshot::default()
        };
        snapshot.tape.push_back(tape_entry(1, "KAT", "\"cat\""));
        renderer.draw(&snapshot, &mut pixmap.as_mut());

        // T- is the consonant accent: sampled at its left edge, mid-height, clear of the
        // round ends and the centred label
        let t = renderer.keyboard.as_ref().unwrap().keys[1];
        let pixel = pixmap
            .pixel((t.x + 2.0) as u32, (t.y + t.h / 2.0) as u32)
            .unwrap()
            .demultiply();
        assert_eq!([pixel.red(), pixel.green(), pixel.blue()], [232, 162, 74]);
    }

    /// A stand-in for a theory's notation file (the shape lyk's has): `TPHR` is the compound
    /// `FL`, and the outline `ORB` is written its own way (O, R and B, not the table's `SH`)
    const NOTATION: &str = r#"{
        "number": "letters",
        "left": {"TPH": "N", "TP": "F", "HR": "L", "TPHR": "FL", "PH": "M"},
        "right": {"PB": "N", "PL": "M", "RB": "SH"},
        "outlines": {"ORB": "ORB"}
    }"#;

    fn letters(run: &Run) -> String {
        run.iter().map(|key| key.ch).collect()
    }

    fn bits(text: &str) -> u32 {
        crate::steno::layout::parse_stroke(text).unwrap()
    }

    /// lyk's shape with vowel marks and the outlines whose split it knows (`agree`).
    const KNOWN: &str = r#"{
        "number": "letters",
        "left": {"TPH": "N", "TP": "F", "HR": "L", "TPHR": "FL"},
        "right": {"PB": "N", "RB": "Š", "GS": "ŠN"},
        "middle": {"AEU": "Ā", "AOEU": "Ī", "EU": "I", "OE": "Ō"},
        "agree": ["TPHAOEUT", "TPHAO*EUT", "AEU", "AOEU", "WEURB"]
    }"#;

    /// What the keyboard diagram fused for `stroke` held down: each shape's keys and label.
    fn fused_for(renderer: &mut Renderer, stroke: u32) -> Vec<(String, String)> {
        let (w, h) = renderer.size();
        let mut pixmap = Pixmap::new(w, h).unwrap();
        renderer.note_shapes.clear();
        let snapshot = OverlaySnapshot {
            layer: Some("steno".into()),
            held: stroke,
            chord: stroke,
            ..OverlaySnapshot::default()
        };
        renderer.draw(&snapshot, &mut pixmap.as_mut());
        let mut drawn: Vec<(String, String)> = renderer
            .note_shapes
            .values()
            .map(|shape| {
                (
                    crate::steno::layout::render_stroke(shape.merge.bits),
                    shape.merge.label.clone().unwrap_or_default(),
                )
            })
            .collect();
        drawn.sort_unstable();
        drawn
    }

    #[test]
    fn the_diagram_fuses_keys_only_for_a_known_split_with_its_symbol() {
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        renderer.set_notation(Some(KNOWN));
        // At rest nothing is struck: every key is its own, with its own letter
        assert_eq!(fused_for(&mut renderer, 0), Vec::<(String, String)>::new());
        // A stroke whose split is not known (a brief, a stroke no entry has): every key its own
        assert_eq!(
            fused_for(&mut renderer, bits("TPHAEPL")),
            Vec::<(String, String)>::new()
        );
        assert_eq!(
            fused_for(&mut renderer, bits("TPHRAOEUTS")),
            Vec::<(String, String)>::new()
        );
        // A known word: N over TPH, Ī over the four vowel keys
        let night = fused_for(&mut renderer, bits("TPHAOEUT"));
        assert!(night.contains(&("TPH".into(), "N".into())), "{night:?}");
        assert!(
            night.iter().filter(|(_, label)| label == "Ī").count() >= 1,
            "{night:?}"
        );
        let vowels: u32 = night
            .iter()
            .filter(|(_, label)| label == "Ī")
            .map(|(keys, _)| bits(keys))
            .fold(0, |a, b| a | b);
        assert_eq!(
            vowels,
            bits("AOEU"),
            "the mark covers every vowel key, never part of them: {night:?}"
        );
        // The star between: its own key, the mark on the vowel keys either side
        let starred = fused_for(&mut renderer, bits("TPHAO*EUT"));
        assert!(
            starred.iter().all(|(keys, _)| !keys.contains('*')),
            "{starred:?}"
        );
        let vowels: u32 = starred
            .iter()
            .filter(|(_, label)| label == "Ī")
            .map(|(keys, _)| bits(keys))
            .fold(0, |a, b| a | b);
        assert_eq!(vowels, bits("AOEU"), "{starred:?}");
        // AEU: A apart from E and U, so each lit key carries the mark, never a partial label
        let day = fused_for(&mut renderer, bits("AEU"));
        assert!(
            !day.is_empty() && day.iter().all(|(_, label)| label == "Ā"),
            "{day:?}"
        );
        let keys: u32 = day.iter().map(|(keys, _)| bits(keys)).fold(0, |a, b| a | b);
        assert_eq!(keys, bits("AEU"), "{day:?}");
        // Š over -RB of wish, I over EU
        let wish = fused_for(&mut renderer, bits("WEURB"));
        assert!(
            wish.contains(&("-RB".into(), "Š".into())) && wish.contains(&("EU".into(), "I".into())),
            "{wish:?}"
        );
    }

    #[test]
    fn a_letter_wrapped_around_another_is_drawn_on_its_own_keys_apart() {
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        renderer.set_notation(Some(r#"{"left": {"SR": "V", "KP": "X"}}"#));
        assert_eq!(letters(&renderer.stroke_run(bits("SKPR"))), "VX");
        // V: its S and R do not touch, so each carries the label; X fused over K and P
        let drawn = fused_for(&mut renderer, bits("SKPR"));
        let v: u32 = drawn
            .iter()
            .filter(|(_, label)| label == "V")
            .map(|(keys, _)| bits(keys))
            .fold(0, |a, b| a | b);
        assert_eq!(v, bits("SR"), "{drawn:?}");
        let x: u32 = drawn
            .iter()
            .filter(|(_, label)| label == "X")
            .map(|(keys, _)| bits(keys))
            .fold(0, |a, b| a | b);
        assert_eq!(x, bits("KP"), "{drawn:?}");
        assert!(
            drawn.iter().all(|(_, label)| label == "V" || label == "X"),
            "{drawn:?}"
        );
    }

    #[test]
    fn with_a_theory_notation_strokes_are_written_short_and_a_piece_is_underlined_as_one() {
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        assert_eq!(letters(&renderer.stroke_run(bits("TPHAEPL"))), "TPHAEPL");
        renderer.set_notation(Some(NOTATION));
        let enemy = renderer.stroke_run(bits("TPHAEPL"));
        assert_eq!(letters(&enemy), "NAEM");
        // An alias is never underlined, though it stands for several keys
        assert_eq!((enemy[0].pair, enemy[3].pair), (None, None));
        assert_eq!(letters(&renderer.stroke_run(bits("TPHROUR"))), "FLOUR");
        let flower = renderer.stroke_run(bits("TPHROUR"));
        assert_eq!((flower[0].pair, flower[1].pair), (None, None));
        assert_eq!(letters(&renderer.stroke_run(bits("2R-R8"))), "#TR-RL");
        // A lookup row is written short, its own entry's way, and a query typed short reads
        let units = renderer.outline_units("ORB/TPHAEPL").unwrap();
        let written: Vec<String> = units[0].iter().map(letters).collect();
        assert_eq!(
            written,
            ["OSH", "NAEM"],
            "no entry of its own for this outline"
        );
        let alone: Vec<String> = renderer.outline_units("ORB").unwrap()[0]
            .iter()
            .map(letters)
            .collect();
        assert_eq!(alone, ["ORB"], "its own entry: O, R, B");
        assert_eq!(
            letters(&renderer.stroke_run(bits("ORB"))),
            "OSH",
            "the table"
        );
        assert!(renderer.outline_units("NAEM / FLOUR").is_some());
        // A tape line takes its split from the daemon
        assert_eq!(
            letters(&renderer.stroke_run_split(bits("ORB"), Some(&[]))),
            "ORB"
        );
        // Back to none: Plover's notation again
        renderer.set_notation(None);
        assert_eq!(letters(&renderer.stroke_run(bits("TPHAEPL"))), "TPHAEPL");
    }

    #[test]
    fn the_keyboard_groups_follow_how_the_stroke_is_written() {
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        renderer.set_notation(Some(NOTATION));
        let (w, h) = renderer.size();
        let mut pixmap = Pixmap::new(w, h).unwrap();
        let flower = bits("TPHROUR");
        let snapshot = OverlaySnapshot {
            layer: Some("steno".into()),
            held: flower,
            chord: flower,
            ..OverlaySnapshot::default()
        };
        renderer.draw(&snapshot, &mut pixmap.as_mut());
        // flower: F (TP) and L (HR), not the biggest fixed group N (TPH) and R
        let mut drawn: Vec<(u32, Option<String>)> = renderer
            .note_shapes
            .values()
            .map(|shape| (shape.merge.bits, shape.merge.label.clone()))
            .collect();
        drawn.sort_unstable();
        assert_eq!(
            drawn,
            [
                (bits("TP"), Some("F".to_string())),
                (bits("HR"), Some("L".to_string()))
            ]
        );
        // An outline written its own way splits its own way: ORB is O, R, B (no SH group)
        renderer.note_shapes.clear();
        let orb = bits("ORB");
        let snapshot = OverlaySnapshot {
            held: orb,
            chord: orb,
            ..snapshot
        };
        renderer.draw(&snapshot, &mut pixmap.as_mut());
        assert!(renderer.note_shapes.is_empty());
    }

    #[test]
    fn only_raw_key_letters_are_underlined_never_a_notation_spelling() {
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        renderer.set_notation(Some(
            r#"{"left": {"KP": "X", "SR": "V", "TPH": "N"}, "middle": {"AEU": "Ā"}}"#,
        ));
        let pairs = |run: &Run| -> Vec<(char, Option<u32>)> {
            run.iter().map(|key| (key.ch, key.pair)).collect()
        };
        // `T` beside `X` (`KP`), `K` the same finger as `T`: X is not underlined with it
        let run = renderer.stroke_run(bits("TKP"));
        assert_eq!(letters(&run), "TX");
        assert_eq!(run[1].pair, None);
        // `V` and `N` struck together, the vowel mark too: nothing underlined
        let run = renderer.stroke_run_split(
            bits("STPHRAEU"),
            Some(&[bits("SR"), bits("TPH"), bits("AEU")]),
        );
        assert_eq!(letters(&run), "VNĀ");
        assert!(
            run.iter().all(|key| key.pair.is_none()),
            "{:?}",
            pairs(&run)
        );
        // A group written as its own keys' letters is raw keys: one finger's pair underlined
        let run = renderer.stroke_run_split(bits("TKAT"), Some(&[bits("TK")]));
        assert_eq!(letters(&run), "TKAT");
        assert!(
            run[0].pair.is_some() && run[0].pair == run[1].pair,
            "{:?}",
            pairs(&run)
        );
    }

    #[test]
    fn the_keyboard_shows_the_groups_the_text_is_written_with_wherever_it_is_written() {
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        renderer.set_notation(Some(
            r#"{"left": {"SR": "V", "TPH": "N", "STPHR": "SNT"}, "agree": [], "unknown": "table"}"#,
        ));
        let stroke = bits("STPHR");
        let vn = vec![bits("SR"), bits("TPH")];
        let groups = |renderer: &Renderer, snapshot: &OverlaySnapshot, hint: u32| {
            let mut groups: Vec<(String, String)> = renderer
                .diagram_groups(snapshot, hint)
                .into_iter()
                .map(|(keys, label)| (crate::steno::layout::render_stroke(keys), label))
                .collect();
            groups.sort_unstable();
            groups
        };
        let v_n = vec![
            ("SR".to_string(), "V".to_string()),
            ("TPH".into(), "N".into()),
        ];
        let snt = vec![("STPHR".to_string(), "SNT".to_string())];
        // Let go: the last stroke as its tape line, split as a plugin read it
        let mut entry = tape_entry(1, "STPHR", "\"word\"");
        entry.split = Some(vn.clone());
        assert_eq!(
            letters(&renderer.stroke_run_as(stroke, renderer.tape_split(&entry).as_deref(), false)),
            "VN"
        );
        let mut snapshot = OverlaySnapshot {
            layer: Some("steno".into()),
            last: stroke,
            ..OverlaySnapshot::default()
        };
        snapshot.tape.push_back(entry);
        assert_eq!(groups(&renderer, &snapshot, 0), v_n);
        // Held: as the live line, from the preview's split
        let held = OverlaySnapshot {
            chord: stroke,
            held: stroke,
            preview: Some(crate::steno::preview::Preview {
                chord: stroke,
                split: Some(vn),
                ..Default::default()
            }),
            ..snapshot.clone()
        };
        let live = renderer.live_entry(&held).unwrap();
        assert_eq!(
            letters(&renderer.stroke_run_as(stroke, renderer.tape_split(&live).as_deref(), false)),
            "VN"
        );
        assert_eq!(groups(&renderer, &held, 0), v_n);
        // No split known anywhere: the table's, in the text and on the keyboard alike
        let bare = OverlaySnapshot {
            preview: None,
            ..held
        };
        assert_eq!(letters(&renderer.stroke_run(stroke)), "SNT");
        assert_eq!(groups(&renderer, &bare, 0), snt);
        // An outline mode writing the layout's keys: no groups, as its text has none
        let mut raw_line = tape_entry(2, "STPHR", "");
        raw_line.outline = Some(true);
        let mut keys_snapshot = snapshot.clone();
        keys_snapshot.tape.push_back(raw_line);
        assert_eq!(
            groups(&renderer, &keys_snapshot, 0),
            Vec::<(String, String)>::new()
        );
        // A lookup: the stroke of the row stepped through, as the row writes it; a phrase's
        // first stroke is its first word's, not its last
        let lookup = |outline: &str, strokes: Vec<u32>, mode: LookupMode| OverlaySnapshot {
            lookup: Some(LookupView {
                query: String::new(),
                rows: vec![LookupRow {
                    text: "x".into(),
                    outline: outline.into(),
                }],
                hint: strokes.first().copied().unwrap_or(0),
                strokes,
                mode,
            }),
            ..OverlaySnapshot::default()
        };
        let phrase = lookup("STPHR / SR", Vec::new(), LookupMode::Phrase);
        assert_eq!(groups(&renderer, &phrase, stroke), snt);
        let add = lookup("SR/STPHR", vec![stroke], LookupMode::Add);
        assert_eq!(groups(&renderer, &add, stroke), snt);
        let mut stepped = lookup("SR/STPHR", vec![bits("SR"), stroke], LookupMode::Word);
        renderer.set_step(0);
        assert_eq!(
            groups(&renderer, &stepped, bits("SR")),
            [("SR".to_string(), "V".to_string())]
        );
        renderer.set_step(1);
        assert_eq!(groups(&renderer, &stepped, stroke), snt);
        // A lookup with nothing to show lights nothing, though a stroke was struck before
        stepped.last = stroke;
        assert_eq!(
            groups(&renderer, &stepped, 0),
            Vec::<(String, String)>::new()
        );
    }

    #[test]
    fn without_a_notation_file_a_frame_is_drawn_exactly_as_before() {
        let config = OverlayConfig::default();
        let mut snapshot = OverlaySnapshot {
            layer: Some("steno".into()),
            held: bits("TPHR"),
            chord: bits("TPHROUR"),
            ..OverlaySnapshot::default()
        };
        snapshot
            .tape
            .push_back(tape_entry(1, "TPHAEPL", "\"enemy\""));
        snapshot.tape.push_back(tape_entry(2, "ORB", "\"orb\""));
        let frame = |renderer: &mut Renderer| {
            let (w, h) = renderer.size();
            let mut pixmap = Pixmap::new(w, h).unwrap();
            renderer.draw(&snapshot, &mut pixmap.as_mut());
            pixmap.data().to_vec()
        };
        let before = frame(&mut Renderer::new(&config, 1, 900).unwrap());
        let mut renderer = Renderer::new(&config, 1, 900).unwrap();
        renderer.set_notation(Some(NOTATION));
        let short = frame(&mut renderer);
        assert_ne!(before, short, "the notation changes the drawing");
        renderer.set_notation(None);
        assert_eq!(frame(&mut renderer), before);
        // A file that cannot be read is no notation at all
        renderer.set_notation(Some("not json"));
        assert_eq!(frame(&mut renderer), before);
    }

    #[test]
    fn a_key_beyond_the_standard_23_lights_up_in_its_own_badge() {
        let config = OverlayConfig::default();
        let layout = test_layout_with_join();
        let mut renderer = Renderer::with_layout(&config, 1, 900, layout.clone()).unwrap();
        let (w, h) = renderer.size();
        let mut pixmap = Pixmap::new(w, h).unwrap();
        let bit = Keyboard::extra_bit(&layout, 0);
        let snapshot = OverlaySnapshot {
            layer: Some("steno".into()),
            held: bit,
            chord: bit,
            ..OverlaySnapshot::default()
        };
        renderer.draw(&snapshot, &mut pixmap.as_mut());

        let badge = renderer.keyboard.as_ref().unwrap().extra[0];
        let pixel = pixmap
            .pixel((badge.x + 2.0) as u32, (badge.y + badge.h / 2.0) as u32)
            .unwrap()
            .demultiply();
        assert_ne!(
            [pixel.red(), pixel.green(), pixel.blue()],
            [0, 0, 0],
            "the badge should be filled with its lit colour, not left empty"
        );

        // A standard key is untouched by the extra key's own bit
        let s = renderer.keyboard.as_ref().unwrap().keys[0];
        let unlit = pixmap
            .pixel((s.x + 2.0) as u32, (s.y + 2.0) as u32)
            .unwrap()
            .demultiply();
        assert_ne!(
            [pixel.red(), pixel.green(), pixel.blue()],
            [unlit.red(), unlit.green(), unlit.blue()],
            "lighting the extra key must not also light an unrelated standard key"
        );
    }

    #[test]
    fn there_is_no_background_unless_asked_for() {
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        let (w, h) = renderer.size();
        let mut pixmap = Pixmap::new(w, h).unwrap();
        renderer.draw(&OverlaySnapshot::default(), &mut pixmap.as_mut());
        // The bottom-right corner, below the keyboard and far from any content, is fully transparent
        assert_eq!(pixmap.pixel(w - 1, h - 1).unwrap().alpha(), 0);

        let config = OverlayConfig {
            background: 0.5,
            ..OverlayConfig::default()
        };
        let mut renderer = Renderer::new(&config, 1, 900).unwrap();
        renderer.draw(&OverlaySnapshot::default(), &mut pixmap.as_mut());
        let alpha = pixmap.pixel(w - 1, h - 1).unwrap().alpha();
        assert!((126..=129).contains(&alpha), "{alpha}");
    }

    #[test]
    fn the_tape_runs_the_screen_height_above_the_keyboard() {
        let config = OverlayConfig::default();
        let config = OverlayConfig {
            tape_lines: Some(99),
            ..config
        };
        let short = Renderer::new(&config, 1, 600).unwrap();
        let tall = Renderer::new(&config, 1, 1900).unwrap();
        assert!(tall.tape_lines() > short.tape_lines() * 2);
        assert!(short.tape_lines() > 5);

        // Every line, and the keyboard below it, stays inside the surface
        let top = (tall.tape_lines() as f32).mul_add(-tall.line_height, tall.tape_bottom);
        assert!(top >= 0.0, "tape starts at {top}");
        let keys = tall.keyboard.as_ref().unwrap();
        assert!(keys.keys.iter().map(Rect::bottom).fold(0.0, f32::max) <= 1900.0);
        assert!(
            keys.keys[22].y > tall.tape_bottom,
            "keyboard is below the tape"
        );

        // Left alone, the tape fills the screen: the same as asking for far more than fits
        let default = Renderer::new(&OverlayConfig::default(), 1, 1900).unwrap();
        assert_eq!(default.tape_lines(), tall.tape_lines());
        let top = (default.tape_lines() as f32).mul_add(-default.line_height, default.tape_bottom);
        assert!(
            (0.0..14.0).contains(&top),
            "the line grid starts just above the margin: {top}"
        );
        // `tape_lines` caps it; zero is allowed
        let capped = OverlayConfig {
            tape_lines: Some(5),
            ..OverlayConfig::default()
        };
        assert_eq!(Renderer::new(&capped, 1, 1900).unwrap().tape_lines(), 5);
        let off = OverlayConfig {
            tape: false,
            ..OverlayConfig::default()
        };
        assert_eq!(Renderer::new(&off, 1, 1900).unwrap().tape_lines(), 0);
    }

    #[test]
    fn a_capped_tape_is_spaced_as_the_full_one_so_a_peek_moves_nothing() {
        for height in [900, 1080, 1440] {
            let capped = OverlayConfig {
                tape_lines: Some(6),
                ..OverlayConfig::default()
            };
            let capped = Renderer::new(&capped, 1, height).unwrap();
            let full = Renderer::new(&OverlayConfig::default(), 1, height).unwrap();
            assert!((capped.line_height - full.line_height).abs() < f32::EPSILON);
        }
    }

    #[test]
    fn a_peek_shows_the_capped_tape_at_full_height_until_it_ends() {
        let capped = OverlayConfig {
            tape_lines: Some(6),
            ..OverlayConfig::default()
        };
        let full = Renderer::new(&OverlayConfig::default(), 1, 1900).unwrap();
        let mut renderer = Renderer::new(&capped, 1, 1900).unwrap();
        let (w, h) = renderer.size();
        let mut pixmap = Pixmap::new(w, h).unwrap();
        let resting = OverlaySnapshot::default();
        let peeking = OverlaySnapshot {
            tape_peek: true,
            ..OverlaySnapshot::default()
        };
        renderer.draw(&resting, &mut pixmap.as_mut());
        assert_eq!(renderer.tape_lines(), 6);
        let epoch = renderer.layers.epoch;
        renderer.draw(&peeking, &mut pixmap.as_mut());
        assert_eq!(renderer.tape_lines(), full.tape_lines());
        assert!((renderer.line_height - full.line_height).abs() < f32::EPSILON);
        assert!(renderer.layers.epoch > epoch, "the tape is drawn again");
        // Held on: nothing more to redraw for it
        let epoch = renderer.layers.epoch;
        renderer.draw(&peeking, &mut pixmap.as_mut());
        assert_eq!(renderer.layers.epoch, epoch);
        renderer.draw(&resting, &mut pixmap.as_mut());
        assert_eq!(renderer.tape_lines(), 6);
        assert!(renderer.layers.epoch > epoch);

        // The peek's own chord held draws no live line
        let held = OverlaySnapshot {
            chord: 0b110,
            held: 0b110,
            ..peeking.clone()
        };
        assert!(renderer.live_entry(&held).is_none());
        assert!(renderer
            .live_entry(&OverlaySnapshot {
                tape_peek: false,
                ..held
            })
            .is_some());

        // No tape, no peek; an uncapped tape is already full
        let off = OverlayConfig {
            tape: false,
            ..OverlayConfig::default()
        };
        let mut off = Renderer::new(&off, 1, 1900).unwrap();
        off.draw(&peeking, &mut pixmap.as_mut());
        assert_eq!(off.tape_lines(), 0);
        let mut uncapped = Renderer::new(&OverlayConfig::default(), 1, 1900).unwrap();
        uncapped.draw(&resting, &mut pixmap.as_mut());
        let epoch = uncapped.layers.epoch;
        uncapped.draw(&peeking, &mut pixmap.as_mut());
        assert_eq!(uncapped.layers.epoch, epoch);
    }

    #[test]
    fn the_fade_is_only_the_last_few_lines_at_the_top() {
        for lines in [6, 8, 40, 400] {
            let ramp: Vec<f32> = (0..lines)
                .map(|row| line_fade(row, lines, 0.2, 5))
                .collect();
            // everything but the last five lines is exactly full strength
            assert!(
                ramp[..lines - 5].iter().all(|&f| f == 1.0),
                "{lines}: {ramp:?}"
            );
            // the last five fall in even steps to the floor at the very top
            assert!(
                ramp[lines - 5..].iter().all(|&f| f < 1.0),
                "{lines}: {ramp:?}"
            );
            assert!(
                (ramp[lines - 1] - 0.2).abs() < 1e-6,
                "{lines}: top is the floor"
            );
            let tail = &ramp[lines - 6..];
            assert!(
                tail.windows(2).all(|pair| pair[0] > pair[1]),
                "monotonic: {tail:?}"
            );
            let steps: Vec<f32> = tail.windows(2).map(|p| p[0] - p[1]).collect();
            assert!(
                steps.iter().all(|s| (s - 0.16).abs() < 1e-5),
                "even steps: {steps:?}"
            );
        }
        // the number of fading lines is the knob
        let ramp: Vec<f32> = (0..20).map(|row| line_fade(row, 20, 0.0, 3)).collect();
        assert_eq!(ramp.iter().filter(|&&f| f < 1.0).count(), 3);
        // past the top stays at the floor; a floor of 1 or no fading lines turns it off;
        // out-of-range floors are clamped; a tape too short for the fade is never faded away whole
        assert!((line_fade(99, 8, 0.25, 5) - 0.25).abs() < 1e-6);
        assert!((0..8).all(|row| line_fade(row, 8, 1.0, 5) == 1.0));
        assert!((0..8).all(|row| line_fade(row, 8, 0.0, 0) == 1.0));
        assert!((line_fade(7, 8, -3.0, 5)).abs() < 1e-6);
        assert_eq!(line_fade(7, 8, 9.0, 5), 1.0);
        assert_eq!(line_fade(0, 1, 0.0, 5), 1.0);
        assert_eq!(line_fade(0, 0, 0.0, 5), 1.0);
        assert_eq!(line_fade(0, 3, 0.0, 5), 1.0, "the newest line never fades");
    }

    /// Renders a full tape at full strength and returns `(ink above, gap below)` in physical
    /// pixels: the rows of clear space above the first inked row of the tape and below the
    /// lowest key outline.
    fn tape_ink_margins(config: &OverlayConfig, scale: u32, height: u32) -> (u32, f32) {
        let mut renderer = Renderer::new(config, scale, height).unwrap();
        let (w, h) = renderer.size();
        let mut snapshot = OverlaySnapshot {
            layer: Some("steno".into()),
            ..OverlaySnapshot::default()
        };
        for i in 0..renderer.tape_lines() {
            snapshot
                .tape
                .push_back(tape_entry(i as u64 + 1, "TEFT", "\"test\""));
        }
        let mut pixmap = Pixmap::new(w, h).unwrap();
        renderer.draw(&snapshot, &mut pixmap.as_mut());
        let first = (0..h)
            .find(|&y| (0..w).any(|x| pixmap.pixel(x, y).unwrap().alpha() > 128))
            .expect("the tape has ink");
        let keys = renderer.keyboard.as_ref().unwrap();
        let below = h as f32 - keys.keys.iter().map(Rect::bottom).fold(0.0, f32::max);
        (first, below)
    }

    #[test]
    fn the_tape_margin_above_is_the_margin_below_the_keyboard() {
        // The first line's topmost ink starts as far below the top of the surface as the
        // keyboard's lowest edge is above its bottom, within a pixel or two, at every
        // margin, scale and height
        let loose = |margin_y| OverlayConfig {
            margin_y,
            tape_fade: 1.0,
            text_opacity: 1.0,
            ..OverlayConfig::default()
        };
        for height in [1080, 1440, 2160] {
            for scale in [1, 2] {
                for margin_y in [6, 14, 30, 60] {
                    let (above, below) = tape_ink_margins(&loose(margin_y), scale, height);
                    assert!(
                        (below - (margin_y * scale) as f32).abs() < 0.01,
                        "{height}@{scale}: the keyboard is {below} px above the bottom for margin {margin_y}"
                    );
                    assert!(
                        (above as f32 - below).abs() <= 2.0,
                        "{height}@{scale} margin {margin_y}: {above} px above the tape, {below} below the keyboard"
                    );
                }
            }
        }
        // a margin below the floor is raised to it, for both ends
        let (above, below) = tape_ink_margins(&loose(0), 1, 1080);
        assert!((below - MIN_MARGIN_Y).abs() < 0.01 && (above as f32 - below).abs() <= 2.0);
        // capped: the tape is not stretched and still never rises above the margin
        let capped = OverlayConfig {
            tape_lines: Some(5),
            ..OverlayConfig::default()
        };
        let r = Renderer::new(&capped, 1, 1080).unwrap();
        assert!((5.0f32).mul_add(-r.line_height, r.tape_bottom) > 14.0);
    }

    #[test]
    fn lines_fitting_the_screen_follow_its_height() {
        let fits = |h| {
            Renderer::new(&OverlayConfig::default(), 1, h)
                .unwrap()
                .tape_lines()
        };
        let (a, b, c) = (fits(1080), fits(1440), fits(2160));
        assert!(a > 30, "1080 shows {a} lines");
        assert!(a < b && b < c, "{a} {b} {c}");
        // 360 more pixels of height add about 360 / line pitch lines
        let line = Renderer::new(&OverlayConfig::default(), 1, 1080)
            .unwrap()
            .line_height;
        assert!(((b - a) as f32 - 360.0 / line).abs() <= 1.0);
        // never more than the entries the overlay is sent
        let huge = OverlayConfig {
            text_scale: 0.3,
            ..OverlayConfig::default()
        };
        assert!(Renderer::new(&huge, 1, 4000).unwrap().tape_lines() <= TAPE_CAPACITY);
    }

    fn row_alpha(pixmap: &Pixmap, renderer: &Renderer, h: u32, row_top: f32) -> u8 {
        let words_x = renderer.words_left as u32;
        let y0 = row_top.max(0.0) as u32;
        let y1 = ((row_top + renderer.line_height).ceil() as u32).min(h);
        (y0..y1)
            .flat_map(|y| (words_x..(words_x + 20).min(pixmap.width())).map(move |x| (x, y)))
            .filter_map(|(x, y)| pixmap.pixel(x, y))
            .map(|p| p.alpha())
            .max()
            .unwrap_or(0)
    }

    #[test]
    fn the_tape_actually_fades_toward_the_top_not_the_bottom() {
        // `line_fade` alone can't catch a caller passing it the wrong row; this draws a full
        // tape and checks which end of the screen comes out dim, and that it is gradual.
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 1080).unwrap();
        let (w, h) = renderer.size();
        let lines = renderer.tape_lines();
        let mut snapshot = OverlaySnapshot {
            layer: Some("steno".into()),
            ..OverlaySnapshot::default()
        };
        // Oldest (seq 1) first, newest (seq `lines`) last - a VecDeque's back is the newest
        for seq in 1..=lines as u64 {
            snapshot
                .tape
                .push_back(tape_entry(seq, "KAT", &format!("\"w{seq}\"")));
        }
        let mut pixmap = Pixmap::new(w, h).unwrap();
        renderer.draw(&snapshot, &mut pixmap.as_mut());

        let first_top = (lines as f32).mul_add(-renderer.line_height, renderer.tape_bottom);
        let alphas: Vec<u8> = (0..lines)
            .map(|row| {
                let top = (row as f32).mul_add(renderer.line_height, first_top);
                row_alpha(&pixmap, &renderer, h, top)
            })
            .collect();
        // row 0 is the oldest, at the top
        assert!(alphas[0] < alphas[lines - 1], "{alphas:?}");
        assert!(
            alphas[0] > 20,
            "the oldest line is faint but still there: {alphas:?}"
        );
        // Only the last five lines fade, getting dimmer going up; every other line is the same
        // full strength as the newest
        let full = alphas[lines - 1];
        assert!(full >= 150, "the newest is strong: {alphas:?}");
        assert!(
            alphas[5..].iter().all(|&a| a.abs_diff(full) <= 4),
            "below the fade every line is at full strength: {alphas:?}"
        );
        assert!(
            alphas[..5].iter().all(|&a| a < full - 8),
            "the last five fade: {alphas:?}"
        );
        assert!(
            alphas[..5].windows(2).all(|p| p[0] < p[1]),
            "dimmer going up: {alphas:?}"
        );
    }

    #[test]
    fn a_tape_nowhere_near_full_does_not_fade_its_one_line() {
        // A single line sits snug against the keyboard with the tape's height empty above it:
        // it is the newest line, so it is full strength, however tall the tape could be.
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        let (w, h) = renderer.size();
        let mut snapshot = OverlaySnapshot {
            layer: Some("steno".into()),
            ..OverlaySnapshot::default()
        };
        snapshot.tape.push_back(tape_entry(1, "KAT", "\"cat\""));
        let mut pixmap = Pixmap::new(w, h).unwrap();
        renderer.draw(&snapshot, &mut pixmap.as_mut());

        let only_row = renderer.tape_bottom - renderer.line_height;
        // Full strength is the text opacity plus the shadow under it
        assert!(
            row_alpha(&pixmap, &renderer, h, only_row) >= 150,
            "the tape's one and only line should be at full strength, not faded"
        );
    }

    #[test]
    fn steno_letters_never_overlap_their_neighbours() {
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        // A stroke is as wide as its letters each advance plus the small letter gap, so a
        // letter never runs into the next one, and a wide letter gets more room than a narrow one
        let kat = renderer.stroke_run(crate::steno::layout::parse_stroke("KAT").unwrap());
        let letters: Vec<char> = kat.iter().map(|key| key.ch).collect();
        let expected: f32 = letters
            .iter()
            .map(|&c| renderer.strokes.get(c).advance * (1.0 + SLOT_GAP))
            .sum();
        assert!((renderer.run_width(&kat, 0) - expected).abs() < 0.01);
        let (t, w) = (
            Keyboard::label(&renderer.layout, 1),
            Keyboard::label(&renderer.layout, 4),
        );
        assert_eq!((t, w), ('T', 'W'));
        assert!(renderer.strokes.get(w).advance > renderer.strokes.get(t).advance);
    }

    #[test]
    fn the_text_is_big_enough_to_read_and_the_words_are_the_biggest_thing() {
        let renderer = Renderer::new(&OverlayConfig::default(), 1, 1080).unwrap();
        let (strokes, words, label) = (
            renderer.strokes.pixel_size(),
            renderer.words.pixel_size(),
            renderer.labels.pixel_size(),
        );
        // The default panel is 340 px wide: readable, not huge. The strokes are about the size of
        // the keys' own labels, and the words at least as big
        assert!((20.0..=30.0).contains(&strokes), "strokes are {strokes} px");
        assert!(
            strokes >= label,
            "strokes ({strokes}) are smaller than key labels ({label})"
        );
        assert!(words >= strokes, "the words must be the biggest text");
        assert!(words <= 32.0, "words are {words} px, too big");
        // Lines are compact: a line is about as tall as the words' text size, with no gap
        // between one entry and the next beyond the underline's room
        assert!(renderer.line_height >= words * 0.8);
        assert!(
            renderer.line_height <= words * 1.05,
            "{}",
            renderer.line_height
        );
        // A typical eight-key stroke takes well over half the paper, and the words get the larger share
        let mut renderer = renderer;
        let eight = renderer.stroke_run(crate::steno::layout::parse_stroke("STKPWHRA").unwrap());
        let width = renderer.run_width(&eight, 0);
        let paper = renderer.paper_right - renderer.paper_left;
        assert!(
            width <= paper * 1.15,
            "eight keys ({width}) overflow the paper ({paper})"
        );
        assert!(
            width >= paper * 0.5,
            "eight keys ({width}) leave the paper empty ({paper})"
        );
        assert!(
            renderer.words_right - renderer.words_left > paper,
            "the words get more room than the strokes"
        );
    }

    #[test]
    fn a_stroke_too_long_for_the_paper_is_set_smaller_and_still_fits() {
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        let (w, h) = renderer.size();
        let long = renderer
            .stroke_run(crate::steno::layout::parse_stroke("STKPWHRAOEUFRPBLGTSDZ").unwrap());
        let paper = renderer.paper_right - renderer.paper_left;
        let last = renderer.last_tier();
        let full = renderer.run_width(&long, 0);
        let smallest = renderer.run_width(&long, last);
        assert!(full > paper, "this stroke should not fit at full size");
        assert!(smallest < full, "the smaller letters are narrower");
        assert!(
            smallest <= paper,
            "a stroke of every key fits the paper in the smallest letters, with no overlap: {smallest} > {paper}"
        );
        assert!(
            renderer.stroke_tiers[last].pixel_size() < renderer.strokes.pixel_size(),
            "the last tier is smaller than full size"
        );
        // The tiers step down: the first one that fits is the one used
        let again = renderer
            .stroke_run(crate::steno::layout::parse_stroke("STKPWHRAOEUFRPBLGTSDZ").unwrap());
        assert_eq!(renderer.fit_tier(&[vec![again]], paper), last);
        let short = renderer.stroke_run(crate::steno::layout::parse_stroke("KAT").unwrap());
        assert_eq!(renderer.fit_tier(&[vec![short]], paper), 0);
        // Drawn, it stays inside the paper (nothing inked left of it)
        let mut pixmap = Pixmap::new(w, h).unwrap();
        let line = [vec![long]];
        let baseline = renderer.tape_bottom - renderer.line_height;
        let (right, max) = (renderer.paper_right, paper);
        renderer.draw_line(
            &mut pixmap.as_mut(),
            &line,
            right,
            max,
            baseline,
            1.0,
            0,
            None,
        );
        let left_of_paper = (0..h)
            .flat_map(|y| (0..renderer.paper_left as u32 - 1).map(move |x| (x, y)))
            .filter_map(|(x, y)| pixmap.pixel(x, y))
            .any(|p| p.alpha() > 0);
        assert!(
            !left_of_paper,
            "a long stroke spilled off the left of the paper"
        );
    }

    #[test]
    fn a_lookup_outline_has_the_tapes_colours_and_underlines() {
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        let view = playing("KAPBD");
        let pixmap = drawn(&mut renderer, &view);
        let paper = (renderer.paper_left as u32, renderer.paper_right as u32);
        let above = (renderer.tape_bottom - renderer.line_height) as u32;
        let pixels: Vec<_> = (0..above)
            .flat_map(|y| (paper.0..paper.1).map(move |x| (x, y)))
            .filter_map(|(x, y)| pixmap.pixel(x, y))
            .filter(|p| p.alpha() > 220)
            .collect();
        // K is a left-hand key (amber), A a vowel (blue), P B D the right hand (purple)
        let amber = pixels
            .iter()
            .any(|p| p.red() > 180 && p.green() > 110 && p.blue() < 120);
        let blue = pixels.iter().any(|p| p.blue() > 180 && p.red() < 140);
        let purple = pixels
            .iter()
            .any(|p| p.blue() > 180 && p.red() > 130 && p.green() < 150);
        assert!(
            amber && blue && purple,
            "amber {amber}, blue {blue}, purple {purple}"
        );
    }

    #[test]
    fn a_lookup_reads_an_outline_with_the_join_key_as_strokes() {
        let renderer =
            Renderer::with_layout(&OverlayConfig::default(), 1, 900, test_layout_with_join())
                .unwrap();
        // `ED/+-D`: one word of two strokes, the second led by the join key in the misc colour
        let units = renderer.outline_units("ED/+-D").unwrap();
        assert_eq!(units.len(), 1);
        assert_eq!(units[0].len(), 2);
        assert_eq!(units[0][1][0].ch, '+');
        assert_eq!(units[0][1][0].color, renderer.theme.accent(KeyGroup::Misc));
        // A phrase is one unit per word; text that is not steno is not drawn as strokes
        assert_eq!(renderer.outline_units("KAT / TKOG").unwrap().len(), 2);
        assert!(renderer.outline_units("what does this type?").is_none());
    }

    #[test]
    fn a_wrapped_outline_never_splits_a_stroke() {
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        let units = renderer
            .outline_units("KAPBD/TKAEUT/STKPWHR/PHAPB")
            .unwrap();
        let strokes: Vec<Run> = units.into_iter().flatten().collect();
        // wrapping packs a line as far as the smallest letters allow, so measure in those
        let last = renderer.last_tier();
        let one = renderer.run_width(&strokes[0], last);
        // Room for about two strokes: they wrap onto further lines, none cut, all in order
        let lines = renderer.wrap_strokes(strokes, one * 2.5);
        assert!(lines.len() > 1, "four strokes should not fit two to a line");
        assert_eq!(lines.iter().flatten().map(Vec::len).sum::<usize>(), 4);
    }

    #[test]
    fn an_extra_key_on_a_stroke_is_drawn_ahead_of_the_standard_keys() {
        let layout = test_layout_with_join();
        let mut renderer =
            Renderer::with_layout(&OverlayConfig::default(), 1, 900, layout.clone()).unwrap();
        let (w, h) = renderer.size();
        let mut pixmap = Pixmap::new(w, h).unwrap();
        let kat = crate::steno::layout::parse_stroke("KAT").unwrap();
        let entry = TapeEntry {
            seq: 1,
            stroke: Keyboard::extra_bit(&layout, 0) | kat,
            text: "\"cat\"".into(),
            unmatched: false,
            repeats: 0,
            transparent: false,
            gone: Vec::new(),
            read: false,
            split: None,
            outline: None,
        };
        let baseline = 100.0;
        renderer.draw_tape_line(&mut pixmap.as_mut(), &entry, baseline, 1.0);

        // The stroke is a run set flush against the words: scan the paper for any ink at all. The
        // exact glyph shape of `^` isn't worth pinning down pixel-by-pixel, but something must be
        // drawn there.
        let x0 = renderer.paper_left.max(0.0) as u32;
        let x1 = (renderer.words_left.ceil() as u32).min(w);
        let y0 = (baseline - renderer.strokes.pixel_size()).max(0.0) as u32;
        let y1 = (baseline as u32 + 2).min(h);
        let lit = (y0..y1)
            .flat_map(|py| (x0..x1).map(move |px| (px, py)))
            .filter_map(|(px, py)| pixmap.pixel(px, py))
            .any(|p| p.alpha() > 0);
        assert!(lit, "the extra key's letter should be drawn on the paper");
    }

    #[test]
    fn a_stroke_in_progress_draws_on_the_tape_before_it_is_released() {
        let config = OverlayConfig::default();
        let mut renderer = Renderer::new(&config, 1, 900).unwrap();
        let (w, h) = renderer.size();
        let mut pixmap = Pixmap::new(w, h).unwrap();
        let t_bit = 1 << renderer.layout.paper_order()[0];

        // Geometry of the tape's newest (bottom-most) line, copied out so sampling doesn't
        // need to borrow `renderer` across the mutable `draw` calls below.
        let paper_left = renderer.paper_left;
        let words_left = renderer.words_left;
        let pixel_size = renderer.strokes.pixel_size();
        let baseline_in_line =
            (renderer.line_height - renderer.words.line_height()) / 2.0 + renderer.words.ascent();
        let baseline = (renderer.tape_bottom - renderer.line_height) + baseline_in_line;
        let sample = |pixmap: &Pixmap| {
            let x0 = paper_left.max(0.0) as u32;
            let x1 = (words_left.ceil() as u32).min(w);
            let y0 = (baseline - pixel_size).max(0.0) as u32;
            let y1 = (baseline as u32 + 2).min(h);
            (y0..y1)
                .flat_map(|py| (x0..x1).map(move |px| (px, py)))
                .filter_map(|(px, py)| pixmap.pixel(px, py))
                .any(|p| p.alpha() > 0)
        };

        // Nothing pressed, nothing on the tape yet: the newest line is blank
        renderer.draw(&OverlaySnapshot::default(), &mut pixmap.as_mut());
        assert!(
            !sample(&pixmap),
            "nothing held: the newest line should be blank"
        );

        // T- held, the stroke not released yet, so it has no dictionary match or text: its
        // letter still appears on the newest line right away, without waiting for a release
        let snapshot = OverlaySnapshot {
            layer: Some("steno".into()),
            held: t_bit,
            chord: t_bit,
            ..OverlaySnapshot::default()
        };
        renderer.draw(&snapshot, &mut pixmap.as_mut());
        assert!(
            sample(&pixmap),
            "a key held mid-stroke should draw on the tape's newest line"
        );
    }

    #[test]
    fn the_live_line_shows_the_preview_dimmed_only_for_the_keys_held_and_when_on() {
        use crate::steno::preview::Preview;
        let t_bit = 1 << Layout::plover().paper_order()[0];
        let snapshot = |preview: Option<Preview>| OverlaySnapshot {
            layer: Some("steno".into()),
            held: t_bit,
            chord: t_bit,
            preview,
            ..OverlaySnapshot::default()
        };
        let preview = |chord: u32| Preview {
            chord,
            text: "it".into(),
            ..Preview::default()
        };
        // The brightest ink in the words column of the newest line
        let ink = |config: &OverlayConfig, snapshot: &OverlaySnapshot| -> u8 {
            let mut renderer = Renderer::new(config, 1, 900).unwrap();
            let (w, h) = renderer.size();
            let mut pixmap = Pixmap::new(w, h).unwrap();
            renderer.draw(snapshot, &mut pixmap.as_mut());
            let (top, bottom) = (
                renderer.tape_bottom - renderer.line_height,
                renderer.tape_bottom,
            );
            let (x0, x1) = (
                renderer.words_left as u32,
                (renderer.words_right as u32).min(w),
            );
            (top.max(0.0) as u32..(bottom as u32).min(h))
                .flat_map(|py| (x0..x1).map(move |px| (px, py)))
                .filter_map(|(px, py)| pixmap.pixel(px, py))
                .map(|p| p.red().max(p.green()).max(p.blue()))
                .max()
                .unwrap_or(0)
        };
        let config = OverlayConfig::default();
        let none = ink(&config, &snapshot(None));
        let shown = ink(&config, &snapshot(Some(preview(t_bit))));
        assert!(shown > none, "the preview is drawn: {shown} > {none}");
        let finished = ink(
            &config,
            &OverlaySnapshot {
                tape: [TapeEntry {
                    seq: 1,
                    stroke: t_bit,
                    text: "\"it\"".into(),
                    unmatched: false,
                    repeats: 0,
                    transparent: false,
                    gone: Vec::new(),
                    read: false,
                    split: None,
                    outline: None,
                }]
                .into(),
                ..OverlaySnapshot::default()
            },
        );
        assert!(
            finished > shown,
            "dimmer than a finished line: {shown} < {finished}"
        );
        assert_eq!(
            ink(&config, &snapshot(Some(preview(t_bit | 2)))),
            none,
            "a preview for other keys is not drawn"
        );
        let off = OverlayConfig {
            preview: false,
            ..OverlayConfig::default()
        };
        assert_eq!(ink(&off, &snapshot(Some(preview(t_bit)))), none, "off");
    }

    #[test]
    fn a_transparent_stroke_is_dimmed_on_the_tape_and_can_be_left_out() {
        let entry = |seq: u64, transparent: bool| TapeEntry {
            seq,
            stroke: 1 << 7,
            text: "\"x\"".into(),
            unmatched: false,
            repeats: 0,
            transparent,
            gone: Vec::new(),
            read: false,
            split: None,
            outline: None,
        };
        let draw = |config: &OverlayConfig, entries: Vec<TapeEntry>| {
            let mut renderer = Renderer::new(config, 1, 900).unwrap();
            let (w, h) = renderer.size();
            let mut pixmap = Pixmap::new(w, h).unwrap();
            let snapshot = OverlaySnapshot {
                layer: Some("steno".into()),
                tape: entries.into(),
                ..OverlaySnapshot::default()
            };
            renderer.draw(&snapshot, &mut pixmap.as_mut());
            pixmap.data().to_vec()
        };
        let ink = |data: &[u8]| data.chunks(4).map(|p| u64::from(p[3])).sum::<u64>();
        let config = OverlayConfig::default();
        let ordinary = draw(&config, vec![entry(1, false)]);
        let dimmed = draw(&config, vec![entry(1, true)]);
        assert!(
            ink(&dimmed) > 0 && ink(&dimmed) < ink(&ordinary),
            "dimmed, not gone"
        );
        // Left out, it is as if it was never on the tape; kept, the real line is not disturbed
        let hide = OverlayConfig {
            tape_transparent: false,
            ..OverlayConfig::default()
        };
        assert_eq!(draw(&hide, vec![entry(1, false), entry(2, true)]), ordinary);
        assert_ne!(
            draw(&config, vec![entry(1, false), entry(2, true)]),
            ordinary
        );
    }

    #[test]
    fn a_plugin_read_line_is_drawn_with_a_marker_and_its_own_colour() {
        let entry = |read: bool| TapeEntry {
            seq: 1,
            stroke: 1 << 7,
            text: "\"x\"".into(),
            unmatched: false,
            repeats: 0,
            transparent: false,
            gone: Vec::new(),
            read,
            split: None,
            outline: None,
        };
        let draw = |config: &OverlayConfig, read: bool| {
            let mut renderer = Renderer::new(config, 1, 900).unwrap();
            let (w, h) = renderer.size();
            let mut pixmap = Pixmap::new(w, h).unwrap();
            let snapshot = OverlaySnapshot {
                layer: Some("steno".into()),
                tape: [entry(read)].into(),
                ..OverlaySnapshot::default()
            };
            renderer.draw(&snapshot, &mut pixmap.as_mut());
            pixmap.data().to_vec()
        };
        let plain = OverlayConfig {
            tape_read_marker: String::new(),
            tape_read_color: None,
            ..OverlayConfig::default()
        };
        let marked = OverlayConfig {
            tape_read_color: None,
            ..OverlayConfig::default()
        };
        let tinted = OverlayConfig {
            tape_read_marker: String::new(),
            ..OverlayConfig::default()
        };
        let ordinary = draw(&OverlayConfig::default(), false);
        // Turned off, a reading is drawn as any entry; a flag alone changes nothing then
        assert_eq!(draw(&plain, true), draw(&plain, false));
        // The default draws it differently from an entry, by marker alone and by colour alone
        assert_ne!(draw(&OverlayConfig::default(), true), ordinary);
        assert_ne!(draw(&marked, true), draw(&marked, false), "the marker");
        assert_ne!(draw(&tinted, true), draw(&tinted, false), "the colour");
    }

    /// The ink colours of a drawn tape line: how many opaque-ish pixels sit near each colour.
    fn tape_ink(stroke_keys: &[usize], fade: f32) -> [usize; 4] {
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        let (w, h) = renderer.size();
        let mut pixmap = Pixmap::new(w, h).unwrap();
        let entry = TapeEntry {
            seq: 1,
            stroke: stroke_keys.iter().fold(0, |bits, slot| bits | (1 << slot)),
            text: "\"x\"".into(),
            unmatched: false,
            repeats: 0,
            transparent: false,
            gone: Vec::new(),
            read: false,
            split: None,
            outline: None,
        };
        renderer.draw_tape_line(&mut pixmap.as_mut(), &entry, 100.0, fade);
        let theme = renderer.theme;
        let near = |p: tiny_skia::PremultipliedColorU8, c: [u8; 4]| {
            let p = p.demultiply();
            p.alpha() > 200
                && p.red().abs_diff(c[0]) < 40
                && p.green().abs_diff(c[1]) < 40
                && p.blue().abs_diff(c[2]) < 40
        };
        let mut counts = [0; 4];
        for py in 0..h {
            for px in 0..w {
                let Some(p) = pixmap.pixel(px, py) else {
                    continue;
                };
                for (i, c) in [theme.left, theme.vowel, theme.right, theme.misc]
                    .into_iter()
                    .enumerate()
                {
                    if near(p, c) {
                        counts[i] += 1;
                    }
                }
            }
        }
        counts
    }

    #[test]
    fn tape_letters_are_coloured_by_hand() {
        // K- (left), A- (vowel), -T (right), and `*` (misc)
        let [left, vowel, right, misc] = tape_ink(&[2, 7, 18], 1.0);
        assert!(left > 10, "the left-hand letter should be amber");
        assert!(vowel > 10, "the vowel should be blue");
        assert!(right > 10, "the right-hand letter should be purple");
        // (bigger letters have more anti-aliased edge pixels that land near any colour, so the
        // green is judged against the real colours rather than against a fixed few pixels)
        assert!(
            misc * 8 < left.min(vowel).min(right),
            "no star on this stroke, so next to no green: {misc} against {left}/{vowel}/{right}"
        );
        let [_, _, _, star] = tape_ink(&[9], 1.0);
        assert!(star > 0, "the star should be green");
    }

    #[test]
    fn a_tape_dash_appears_only_where_steno_order_needs_it() {
        let renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        // -T alone, -S alone, -PB: a bare letter would be read as the left hand
        assert!(renderer.tape_needs_dash(&[18]));
        assert!(renderer.tape_needs_dash(&[19]));
        assert!(renderer.tape_needs_dash(&[14, 15]));
        // -D, -F, -G are only ever the right hand; KPWR-BG's letters fall in steno order
        assert!(!renderer.tape_needs_dash(&[20]));
        assert!(!renderer.tape_needs_dash(&[12]));
        assert!(!renderer.tape_needs_dash(&[2, 3, 4, 6, 15, 17]));
        // a vowel or the star separates the hands, and no right hand needs no dash
        assert!(!renderer.tape_needs_dash(&[1, 7, 18]));
        assert!(!renderer.tape_needs_dash(&[9, 18]));
        assert!(!renderer.tape_needs_dash(&[1, 2]));
    }

    #[test]
    fn keys_one_finger_plays_are_underlined_on_the_tape() {
        // Ink below the baseline is only ever an underline (these letters have no descenders)
        let below = |keys: &[usize]| {
            let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
            let (w, h) = renderer.size();
            let mut pixmap = Pixmap::new(w, h).unwrap();
            let entry = TapeEntry {
                seq: 1,
                stroke: keys.iter().fold(0, |bits, slot| bits | (1 << slot)),
                text: "\"x\"".into(),
                unmatched: false,
                repeats: 0,
                transparent: false,
                gone: Vec::new(),
                read: false,
                split: None,
                outline: None,
            };
            let baseline = 100.0;
            renderer.draw_tape_line(&mut pixmap.as_mut(), &entry, baseline, 1.0);
            let from = baseline as u32 + 2;
            (from..from + 6)
                .flat_map(|py| (0..renderer.words_left as u32).map(move |px| (px, py)))
                .filter_map(|(px, py)| pixmap.pixel(px, py))
                // the letters' dark shadow reaches below the baseline too; only ink is bright
                .filter(|p| u32::from(p.red()) + u32::from(p.green()) + u32::from(p.blue()) > 120)
                .count()
        };
        assert!(below(&[1, 2]) > 0, "T over K go together: underlined");
        assert!(
            below(&[1, 3]) == 0,
            "T and P are different fingers: no underline"
        );
    }

    #[test]
    fn each_part_of_the_keyboard_lights_in_its_own_colour() {
        let theme = Theme::default();
        // One key from each part: T- (left hand), A- (vowel), -F (right hand), `*`
        let cases = [
            (1, theme.left),
            (7, theme.vowel),
            (12, theme.right),
            (9, theme.misc),
        ];
        // They are four different colours, so the check below can tell them apart
        for (i, (_, a)) in cases.iter().enumerate() {
            for (_, b) in &cases[i + 1..] {
                assert_ne!(a, b);
            }
        }
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        let (w, h) = renderer.size();
        for (slot, color) in cases {
            let mut pixmap = Pixmap::new(w, h).unwrap();
            let snapshot = OverlaySnapshot {
                held: 1 << slot,
                chord: 1 << slot,
                ..OverlaySnapshot::default()
            };
            renderer.draw(&snapshot, &mut pixmap.as_mut());
            // The key's left edge, mid-height: clear of the round end and the label
            let key = renderer.keyboard.as_ref().unwrap().keys[slot];
            let pixel = pixmap
                .pixel((key.x + 2.0) as u32, (key.y + key.h / 2.0) as u32)
                .unwrap()
                .demultiply();
            assert_eq!(
                [pixel.red(), pixel.green(), pixel.blue()],
                [color[0], color[1], color[2]],
                "slot {slot}"
            );
        }
    }

    #[test]
    fn the_words_are_not_letter_spaced() {
        let renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        // The words advance by each glyph's own advance, with no letter gap added
        let mut words = GlyphCache::new(
            glyphs::load_font(None, glyphs::BOLD).unwrap(),
            renderer.words.pixel_size(),
        );
        let expected: f32 = "steno".chars().map(|c| words.get(c).advance).sum();
        assert_eq!(words.measure("steno"), expected);
    }

    /// Whether any pixel outside the letter itself got drawn on (a shadow), for `H` in `color`.
    fn shadow_drawn_around_h(color: [u8; 4]) -> bool {
        let mut glyphs = GlyphCache::new(glyphs::load_font(None, glyphs::BOLD).unwrap(), 16.0);
        let mut pixmap = Pixmap::new(40, 40).unwrap();
        draw_char(
            &mut pixmap.as_mut(),
            &mut glyphs,
            'H',
            10.0,
            28.0,
            color,
            1.0,
        );
        let glyph = glyphs.get('H');
        // Where the letter's own pixels are, in pixmap coordinates
        let (x0, y0) = (10 + glyph.left, 28 + glyph.top);
        let covered = |x: i32, y: i32| {
            let (gx, gy) = (x - x0, y - y0);
            gx >= 0
                && gy >= 0
                && (gx as u32) < glyph.width
                && (gy as u32) < glyph.height
                && glyph.mask[(gy as u32 * glyph.width + gx as u32) as usize] > 0
        };
        (0..40).any(|y| {
            (0..40).any(|x| pixmap.pixel(x as u32, y as u32).unwrap().alpha() > 0 && !covered(x, y))
        })
    }

    #[test]
    fn text_on_a_lit_key_has_no_shadow_and_text_on_the_tape_does() {
        // Dark text, which only ever sits on a lit key: just the letter, so it is as sharp
        // as it can be
        assert!(!shadow_drawn_around_h(Theme::default().label_lit));
        // Light text over the wallpaper gets its soft shadow
        assert!(shadow_drawn_around_h(Theme::default().words));
        assert!(shadow_drawn_around_h(Theme::default().label));
    }

    #[test]
    fn the_words_are_at_least_as_big_as_the_strokes() {
        let renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        assert!(renderer.words.pixel_size() >= renderer.strokes.pixel_size());
    }

    #[test]
    fn text_scale_scales_the_text_and_keeps_the_width() {
        let tall = OverlayConfig {
            tape_lines: Some(99),
            ..OverlayConfig::default()
        };
        let normal = Renderer::new(&tall, 1, 900).unwrap();
        let big = Renderer::new(
            &OverlayConfig {
                text_scale: 1.25,
                ..tall
            },
            1,
            900,
        )
        .unwrap();
        assert!(big.strokes.pixel_size() > normal.strokes.pixel_size() * 1.2);
        assert_eq!(big.size().0, normal.size().0);
        // Bigger text means fewer lines fit
        assert!(big.tape_lines() < normal.tape_lines());
    }

    #[test]
    fn keys_are_pads_square_on_top_and_round_at_the_bottom() {
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        let (w, h) = renderer.size();
        let mut pixmap = Pixmap::new(w, h).unwrap();
        renderer.draw(&OverlaySnapshot::default(), &mut pixmap.as_mut());
        // K-, a bottom-row key: the top-row finger keys are squarer at the bottom (see below)
        let t = renderer.keyboard.as_ref().unwrap().keys[2];
        let alpha_at = |dx: f32, y: f32| pixmap.pixel((t.x + dx) as u32, y as u32).unwrap().alpha();

        // Just inside each corner of K-'s bounding box: the top is nearly square, so that
        // spot is part of the pad; the bottom is fully round, so it has no pad, at most the
        // faint rim round it
        let top_corner = alpha_at(2.0, t.y + 2.0);
        let bottom_corner = alpha_at(2.0, t.bottom() - 3.0);
        assert!(
            top_corner > 0,
            "top corner faces the key above, so it is square"
        );
        assert!(bottom_corner < 80, "bottom is a round end");
        assert!(alpha_at(2.0, t.y + t.h / 2.0) > 0, "body of the pad");
    }

    #[test]
    fn the_top_row_finger_keys_have_the_same_corners_at_the_bottom_as_the_top() {
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        let (w, h) = renderer.size();
        let mut pixmap = Pixmap::new(w, h).unwrap();
        renderer.draw(&OverlaySnapshot::default(), &mut pixmap.as_mut());
        let keys = renderer.keyboard.as_ref().unwrap().keys;
        let alpha_at = |slot: usize, y: f32| {
            let k = keys[slot];
            pixmap.pixel((k.x + 2.0) as u32, y as u32).unwrap().alpha()
        };
        // T P H and F P L T D: the bottom corner faces the key below, so it is square
        for slot in [1, 3, 5, 12, 14, 16, 18, 20] {
            assert!(alpha_at(slot, keys[slot].bottom() - 1.0) > 0, "slot {slot}");
        }
        // The rest keep their round ends: K W R, -R -B -G -S -Z, and the tall S and *
        for slot in [0, 2, 4, 6, 9, 13, 15, 17, 19, 21] {
            // no pad there, at most the faint rim round it
            assert!(
                alpha_at(slot, keys[slot].bottom() - 3.0) < 80,
                "slot {slot}"
            );
        }
    }

    #[test]
    fn corners_that_face_another_key_of_the_column_are_square() {
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        let (w, h) = renderer.size();
        let mut pixmap = Pixmap::new(w, h).unwrap();
        renderer.draw(&OverlaySnapshot::default(), &mut pixmap.as_mut());
        let keys = renderer.keyboard.as_ref().unwrap().keys;
        let alpha_at = |slot: usize, y: f32| {
            let k = keys[slot];
            pixmap.pixel((k.x + 1.0) as u32, y as u32).unwrap().alpha()
        };
        // K W R and -R -B -G -S -Z: the top corner is square, right up to the pad's own edge
        for slot in [2, 4, 6, 13, 15, 17, 19, 21] {
            assert!(alpha_at(slot, keys[slot].y + 1.0) > 0, "top of slot {slot}");
        }
        // The top of T, S and the star is still softened, so the corner pixel is mostly empty
        for slot in [0, 1, 9] {
            assert!(alpha_at(slot, keys[slot].y) < 128, "top of slot {slot}");
        }
    }

    #[test]
    fn a_split_key_squares_the_corners_where_its_two_halves_meet() {
        use crate::config::OverlayPlacement;
        let mut config = OverlayConfig::default();
        config.overlay_overrides.insert(
            "+".to_string(),
            OverlayPlacement::SplitKey {
                slot: "S-".to_string(),
                half: Half::Top,
            },
        );
        let mut renderer = Renderer::with_layout(&config, 1, 900, test_layout_with_join()).unwrap();
        let (w, h) = renderer.size();
        let mut pixmap = Pixmap::new(w, h).unwrap();
        renderer.draw(&OverlaySnapshot::default(), &mut pixmap.as_mut());
        let kb = renderer.keyboard.as_ref().unwrap();
        let (join, s) = (kb.extra[0], kb.keys[0]);
        let alpha_at = |x: f32, y: f32| pixmap.pixel(x as u32, y as u32).unwrap().alpha();
        // The join key's bottom and S-'s top face each other, so both are square there
        assert!(
            alpha_at(join.x + 1.0, join.bottom() - 1.0) > 0,
            "join bottom"
        );
        assert!(alpha_at(s.x + 1.0, s.y + 1.0) > 0, "S- top");
        // ...while the join key's top and S-'s bottom keep their own shapes
        assert!(alpha_at(join.x + 1.0, join.y) < 128, "join top is softened");
        assert_eq!(
            alpha_at(s.x + 1.0, s.bottom() - 3.0),
            0,
            "S- bottom is a round end"
        );
    }

    fn number_on_s_config() -> OverlayConfig {
        use crate::config::OverlayPlacement;
        let mut config = OverlayConfig::default();
        config.overlay_overrides.insert(
            "#".to_string(),
            OverlayPlacement::SplitKey {
                slot: "S-".to_string(),
                half: Half::Top,
            },
        );
        config
    }

    #[test]
    fn the_number_key_over_s_is_shaped_like_the_top_half_of_a_split_key() {
        let mut renderer = Renderer::new(&number_on_s_config(), 1, 900).unwrap();
        let (w, h) = renderer.size();
        let mut pixmap = Pixmap::new(w, h).unwrap();
        renderer.draw(&OverlaySnapshot::default(), &mut pixmap.as_mut());
        let kb = renderer.keyboard.as_ref().unwrap();
        let (number, s) = (kb.keys[22], kb.keys[0]);
        let alpha_at = |x: f32, y: f32| pixmap.pixel(x as u32, y as u32).unwrap().alpha();
        // Square where the halves meet, softened on top, S-'s round end kept
        assert!(
            alpha_at(number.x + 1.0, number.bottom() - 1.0) > 0,
            "# bottom"
        );
        assert!(alpha_at(s.x + 1.0, s.y + 1.0) > 0, "S- top");
        assert!(
            alpha_at(number.x + 1.0, number.y) < 128,
            "# top is softened"
        );
        assert_eq!(alpha_at(s.x + 1.0, s.bottom() - 3.0), 0, "S- bottom");
        // The tape ends above the top row, as it ends above the bar without the override
        assert!(renderer.tape_bottom < number.y);
    }

    #[test]
    fn the_number_key_over_s_lights_for_the_number_bit_alone() {
        let mut renderer = Renderer::new(&number_on_s_config(), 1, 900).unwrap();
        let (w, h) = renderer.size();
        let kb = renderer.keyboard.clone().unwrap();
        let (number, s) = (kb.keys[22], kb.keys[0]);
        let draw = |renderer: &mut Renderer, held: u32| {
            let mut pixmap = Pixmap::new(w, h).unwrap();
            let snapshot = OverlaySnapshot {
                held,
                ..OverlaySnapshot::default()
            };
            renderer.draw(&snapshot, &mut pixmap.as_mut());
            pixmap
        };
        let rest = draw(&mut renderer, 0);
        let number_held = draw(&mut renderer, 1 << 22);
        let s_held = draw(&mut renderer, 1);
        // A spot inside each key clear of its letter: its left edge, half way down
        let at = |pixmap: &Pixmap, r: Rect| {
            pixmap
                .pixel((r.x + 3.0) as u32, (r.y + r.h / 2.0) as u32)
                .unwrap()
        };
        assert_ne!(at(&number_held, number), at(&rest, number), "# lights");
        assert_eq!(at(&number_held, s), at(&rest, s), "S- stays dark");
        assert_ne!(at(&s_held, s), at(&rest, s), "S- lights");
        assert_eq!(at(&s_held, number), at(&rest, number), "# stays dark");
    }

    #[test]
    fn the_number_key_over_s_is_underlined_with_s_unless_grouped_itself() {
        let renderer = Renderer::new(&number_on_s_config(), 1, 900).unwrap();
        let g = groups_of(&renderer, "#ST");
        assert_eq!(g[0].0, '#');
        assert_eq!(g[0].1, g[1].1, "{g:?}");
        assert!(g[0].1.is_some());
        // Without the override the number key is in no group
        let plain = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        assert_eq!(groups_of(&plain, "#ST")[0].1, None);
        // A group of its own wins
        let mut config = number_on_s_config();
        config.key_groups.insert("#".to_string(), 77);
        let grouped = Renderer::new(&config, 1, 900).unwrap();
        assert_eq!(groups_of(&grouped, "#ST")[0].1, Some(77));
    }

    #[test]
    fn the_number_key_over_s_leaves_the_default_merges_without_problems() {
        let config = number_on_s_config();
        assert_eq!(
            merge::problems(&config, &Layout::plover()),
            Vec::<String>::new()
        );
        let mut renderer = Renderer::new(&config, 1, 900).unwrap();
        let (w, h) = renderer.size();
        let mut pixmap = Pixmap::new(w, h).unwrap();
        // Every key at once, the number key and the merges with S- among them
        let snapshot = OverlaySnapshot {
            held: (1 << 23) - 1,
            ..OverlaySnapshot::default()
        };
        renderer.draw(&snapshot, &mut pixmap.as_mut());
    }

    /// Writes the diagram with `#` over the top half of `S-` and a join column before the star,
    /// with `#S` held: `OVERLAY_PREVIEW=/tmp/lyk cargo test preview_number_on_s -- --ignored`
    /// writes `/tmp/lyk_number_on_s.ppm`.
    #[test]
    #[ignore = "writes an image for eyeballing"]
    fn preview_number_on_s() {
        use crate::config::OverlayPlacement;
        let base = std::env::var("OVERLAY_PREVIEW").expect("set OVERLAY_PREVIEW");
        let mut config = number_on_s_config();
        config.overlay_overrides.insert(
            "+".to_string(),
            OverlayPlacement::ColumnBefore("*".to_string()),
        );
        let layout = test_layout_with_join();
        let mut renderer = Renderer::with_layout(&config, 1, 600, layout.clone()).unwrap();
        let (w, h) = renderer.size();
        let snapshot = OverlaySnapshot {
            layer: Some("steno".into()),
            held: layout.parse_stroke("#S").unwrap(),
            ..OverlaySnapshot::default()
        };
        let mut pixmap = Pixmap::new(w, h).unwrap();
        renderer.draw(&snapshot, &mut pixmap.as_mut());
        let mut out = format!("P6 {w} {h} 255\n").into_bytes();
        for px in pixmap.data().as_chunks::<4>().0 {
            for c in &px[..3] {
                out.push(c + (60 * (255 - u32::from(px[3])) / 255) as u8);
            }
        }
        std::fs::write(format!("{base}_number_on_s.ppm"), out).unwrap();
    }

    #[test]
    fn the_number_bar_is_a_rounded_rectangle_not_a_pill() {
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        let (w, h) = renderer.size();
        let mut pixmap = Pixmap::new(w, h).unwrap();
        renderer.draw(&OverlaySnapshot::default(), &mut pixmap.as_mut());
        let bar = renderer.keyboard.as_ref().unwrap().keys[22];
        let alpha_at =
            |dx: f32, y: f32| pixmap.pixel((bar.x + dx) as u32, y as u32).unwrap().alpha();
        // A pill would have no pad at the left edge a few pixels in from the top and bottom
        assert!(alpha_at(1.0, bar.y + bar.h / 2.0) > 0, "middle of the end");
        assert!(
            alpha_at(3.0, bar.y + 3.0) > 0,
            "the corner is only softened"
        );
    }

    #[test]
    fn the_pad_path_has_the_radii_asked_for() {
        let r = Rect {
            x: 0.0,
            y: 0.0,
            w: 20.0,
            h: 40.0,
        };
        // A pill: both ends are half the width
        let pill = rounded_rect(r, f32::MAX, f32::MAX).unwrap();
        assert_eq!(pill.bounds().width(), 20.0);
        // Radii that don't fit are clamped instead of producing a bad path
        assert!(rounded_rect(r, 500.0, 500.0).is_some());
        assert!(rounded_rect(r, 3.0, f32::MAX).is_some());
    }

    /// Writes a sample frame as a PPM over a backdrop, to look at the design:
    /// `OVERLAY_PREVIEW=/tmp/overlay.ppm cargo test preview -- --ignored`
    /// Writes the tape and the lookup over white, black and mid-grey to `$OVERLAY_PREVIEW_DIR`:
    /// `OVERLAY_PREVIEW_DIR=/tmp/p cargo test --release preview_backdrops -- --ignored`
    #[test]
    #[ignore = "writes images for eyeballing"]
    fn preview_backdrops() {
        use crate::steno::layout::parse_stroke;
        let dir = std::env::var("OVERLAY_PREVIEW_DIR").expect("set OVERLAY_PREVIEW_DIR");
        std::fs::create_dir_all(&dir).unwrap();
        let words = [
            ("TH", "\"this\""),
            ("S", "\"is\""),
            ("TEFT", "\"test\""),
            ("-T", "\"the\""),
            ("STEPB", "\"steno\""),
            ("STKPWHR", ""),
            ("STKPWHRAOEUFRPBLGTSDZ", "\"everything\""),
            ("PWEUG", "\"big\""),
            ("TKPWAEUPL", "\"game\""),
        ];
        // `OVERLAY_PREVIEW_HEIGHT` renders a taller surface (1080, 1440): the tape fills it
        let surface_height = std::env::var("OVERLAY_PREVIEW_HEIGHT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(900);
        for back_name in ["white", "black", "grey", "photo", "code"] {
            // `OVERLAY_PREVIEW_OPACITY` tries another `text_opacity` than the default
            let mut config = OverlayConfig::default();
            if let Some(opacity) = std::env::var("OVERLAY_PREVIEW_OPACITY")
                .ok()
                .and_then(|v| v.parse().ok())
            {
                config.text_opacity = opacity;
            }
            let mut renderer = Renderer::new(&config, 1, surface_height).unwrap();
            let (w, h) = renderer.size();
            let mut snapshot = OverlaySnapshot {
                layer: Some("steno".into()),
                chord: parse_stroke("STKA*EUFPLT").unwrap(),
                held: parse_stroke("TKA*UPL").unwrap(),
                ..OverlaySnapshot::default()
            };
            for i in 0..renderer.tape_lines() {
                let (stroke, text) = words[i % words.len()];
                snapshot
                    .tape
                    .push_back(tape_entry(i as u64 + 1, stroke, text));
            }
            let write = |name: &str, pixmap: &Pixmap| {
                let mut out = format!("P6 {w} {h} 255\n").into_bytes();
                for (i, px) in pixmap.data().as_chunks::<4>().0.iter().enumerate() {
                    let back = preview_backdrop(back_name, (i as u32 % w, i as u32 / w), h);
                    for (c, b) in px[..3].iter().zip(back) {
                        out.push(c + (b * (255 - u32::from(px[3])) / 255) as u8);
                    }
                }
                std::fs::write(format!("{dir}/{back_name}-{name}.ppm"), out).unwrap();
            };
            let mut pixmap = Pixmap::new(w, h).unwrap();
            renderer.draw(&snapshot, &mut pixmap.as_mut());
            write("tape", &pixmap);
            // and the lookup, which takes the tape's place
            // more results than the area holds: the best-ranked fill it
            let mut view = lookup_view();
            for i in 0..400 {
                let (outline, text) = words[i % words.len()];
                view.rows.push(crate::steno::overlay::LookupRow {
                    text: format!("cand{}", text.trim_matches('"')),
                    outline: outline.into(),
                });
            }
            snapshot.lookup = Some(view);
            let mut pixmap = Pixmap::new(w, h).unwrap();
            renderer.draw(&snapshot, &mut pixmap.as_mut());
            write("lookup", &pixmap);
        }
    }

    /// A backdrop pixel for the previews: flat colours, a noisy photo-like gradient, or a mock
    /// window of dark code over light text bands.
    #[allow(clippy::suboptimal_flops)]
    fn preview_backdrop(name: &str, (x, y): (u32, u32), height: u32) -> [u32; 3] {
        let hash = |a: u32, b: u32| {
            let mut v = a.wrapping_mul(374_761_393) ^ b.wrapping_mul(668_265_263);
            v = (v ^ (v >> 13)).wrapping_mul(1_274_126_177);
            (v ^ (v >> 16)) % 256
        };
        match name {
            "white" => [255, 255, 255],
            "black" => [0, 0, 0],
            "grey" => [150, 150, 155],
            "photo" => {
                let (fx, fy) = (x as f32 / 340.0, y as f32 / height as f32);
                let base = [
                    90.0 + 140.0 * (fx * 6.0 + fy * 9.0).sin().abs(),
                    120.0 + 100.0 * (fy * 7.0 - fx * 3.0).cos(),
                    70.0 + 150.0 * fx * (1.0 - fy) + 30.0 * (fy * 20.0).sin(),
                ];
                let noise = hash(x, y) as f32 - 128.0;
                base.map(|c| (c + noise * 0.25).clamp(0.0, 255.0) as u32)
            }
            _ => {
                let light = (y / 150) % 2 == 1;
                let ink = hash(x / 7, y / 14) < 110 && y % 14 < 8;
                match (light, ink) {
                    (false, false) => [30, 34, 44],
                    (false, true) => [210 - hash(y / 14, 1) / 2, 180, 120],
                    (true, false) => [246, 246, 244],
                    (true, true) => [40, 60, 110],
                }
            }
        }
    }

    #[test]
    #[ignore = "writes an image for eyeballing"]
    fn preview() {
        use crate::steno::layout::parse_stroke;
        let path = std::env::var("OVERLAY_PREVIEW").expect("set OVERLAY_PREVIEW");
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 1080).unwrap();
        let (w, h) = renderer.size();
        let mut snapshot = OverlaySnapshot {
            layer: Some("steno".into()),
            // Keys from every part of the keyboard, so the colours show: some held, some
            // let go of but still in the stroke
            chord: parse_stroke("#STKA*EUFPLT").unwrap(),
            held: parse_stroke("#TKA*UPL").unwrap(),
            ..OverlaySnapshot::default()
        };
        // Through a hub, as the daemon keeps them, so an undo and a correction grey what they
        // took back
        let words = [
            ("TH", "\"this\""),
            ("S", "\" is\""),
            ("A", "\" a\""),
            ("TEFT", "\" test\""),
            ("OF", "\" of\""),
            ("-T", "\" the\""),
            ("STEPB", "\" stone\""),
            ("*", "-6 \"\""),
            ("STEPB", "\" steno\""),
            ("OEFR", "\" over\""),
            ("STKPWHR", "? \" STKPWHR\""),
            ("*", "-8 \"\""),
            ("STEU", "\" city\""),
            ("-Z", "-1 \"ies\""),
            ("STKPWHRAOEUFRPBLGTSDZ", "\" everything\""),
            ("PWEUG", "\" big\""),
            ("TKPWAEUPL", "\" game\""),
            ("KWRAOU", "\" you\""),
        ];
        let hub = crate::steno::overlay::OverlayHub::default();
        for i in 0..renderer.tape_lines() {
            let (stroke, text) = words[i % words.len()];
            let unmatched = text.starts_with('?');
            hub.push_stroke(parse_stroke(stroke).unwrap(), text.into(), unmatched);
        }
        snapshot.tape = hub.snapshot().tape;
        let mut pixmap = Pixmap::new(w, h).unwrap();
        renderer.draw(&snapshot, &mut pixmap.as_mut());
        let mut out = format!("P6 {w} {h} 255\n").into_bytes();
        for (i, px) in pixmap.data().as_chunks::<4>().0.iter().enumerate() {
            // Premultiplied over a wallpaper-like gradient
            let row = i as u32 / w;
            let col = i as u32 % w;
            let backdrop = [70 + row * 50 / h, 60 + col * 40 / w, 100 + row * 60 / h];
            for (c, back) in px[..3].iter().zip(backdrop) {
                out.push(c + (back * (255 - u32::from(px[3])) / 255) as u8);
            }
        }
        std::fs::write(path, out).unwrap();
    }

    /// Writes a tape and a lookup as they look with the lyk layout (the join key on top of `S-`),
    /// at a width from `OVERLAY_WIDTH` (default 340): `OVERLAY_PREVIEW=/tmp/lyk cargo test
    /// preview_lyk -- --ignored` writes `/tmp/lyk_tape.ppm` and `/tmp/lyk_lookup.ppm`.
    #[test]
    #[ignore = "writes an image for eyeballing"]
    fn preview_lyk() {
        use crate::config::OverlayPlacement;
        let base = std::env::var("OVERLAY_PREVIEW").expect("set OVERLAY_PREVIEW");
        let mut config = OverlayConfig::default();
        if let Ok(width) = std::env::var("OVERLAY_WIDTH") {
            config.width = width.parse().unwrap();
        }
        config.overlay_overrides.insert(
            "+".to_string(),
            OverlayPlacement::SplitKey {
                slot: "S-".to_string(),
                half: Half::Top,
            },
        );
        let layout = test_layout_with_join();
        let mut renderer = Renderer::with_layout(&config, 1, 1080, layout.clone()).unwrap();
        let (w, h) = renderer.size();
        let stroke = |text: &str| layout.parse_stroke(text).unwrap();
        let mut snapshot = OverlaySnapshot {
            layer: Some("steno".into()),
            ..OverlaySnapshot::default()
        };
        let lines = [
            ("ED", "\"end\""),
            ("+-D", "\"ed\""),
            ("TKOG", "\"dog\""),
            ("+-Z", "\"s\""),
            ("WAUBG", "\"walk\""),
            ("+-G", "\"ing\""),
            ("-T", "\"the\""),
            ("TPAEUPBLG", "\"fangled\""),
            ("+STKPWHRAOEUFRPBLGTSDZ", ""),
            ("KAT", "\"cat\""),
        ];
        for (i, (strokes, text)) in lines.iter().enumerate() {
            snapshot.tape.push_back(TapeEntry {
                seq: i as u64 + 1,
                stroke: stroke(strokes),
                text: (*text).into(),
                unmatched: text.is_empty(),
                repeats: 0,
                transparent: false,
                gone: Vec::new(),
                read: false,
                split: None,
                outline: None,
            });
        }
        let write = |name: &str, renderer: &mut Renderer, snapshot: &OverlaySnapshot| {
            let mut pixmap = Pixmap::new(w, h).unwrap();
            renderer.draw(snapshot, &mut pixmap.as_mut());
            let mut out = format!("P6 {w} {h} 255\n").into_bytes();
            for (i, px) in pixmap.data().as_chunks::<4>().0.iter().enumerate() {
                let (row, col) = (i as u32 / w, i as u32 % w);
                let backdrop = [70 + row * 50 / h, 60 + col * 40 / w, 100 + row * 60 / h];
                for (c, back) in px[..3].iter().zip(backdrop) {
                    out.push(c + (back * (255 - u32::from(px[3])) / 255) as u8);
                }
            }
            std::fs::write(format!("{base}_{name}.ppm"), out).unwrap();
        };
        write("tape", &mut renderer, &snapshot);

        let row = |text: &str, outline: &str| crate::steno::overlay::LookupRow {
            text: text.into(),
            outline: outline.into(),
        };
        let best = layout.parse_strokes_trimmed("ED/+-D").unwrap();
        snapshot.lookup = Some(LookupView {
            query: "ended".into(),
            rows: vec![
                row("ended", "ED/+-D"),
                row("ending", "ED/+-G"),
                row("end", "ED"),
                row("endo", "EPBD/O"),
            ],
            hint: best[0],
            strokes: best,
            mode: LookupMode::Word,
        });
        renderer.set_step(1);
        write("lookup", &mut renderer, &snapshot);
    }

    fn lookup_view() -> LookupView {
        use crate::steno::overlay::LookupRow;
        LookupView {
            query: "cand".into(),
            rows: vec![
                LookupRow {
                    text: "candy".into(),
                    outline: "KAPBD".into(),
                },
                LookupRow {
                    text: "candle".into(),
                    outline: "KAPBL".into(),
                },
            ],
            hint: crate::steno::layout::parse_stroke("T").unwrap(),
            strokes: Vec::new(),
            mode: LookupMode::Word,
        }
    }

    /// A lookup whose best outline is `outline` (strokes parsed from it), for the animation tests
    fn playing(outline: &str) -> LookupView {
        use crate::steno::overlay::LookupRow;
        let strokes = crate::steno::layout::parse_strokes_trimmed(outline).unwrap();
        LookupView {
            query: "candy".into(),
            rows: vec![LookupRow {
                text: "candy".into(),
                outline: outline.into(),
            }],
            hint: strokes[0],
            strokes,
            mode: LookupMode::Word,
        }
    }

    fn drawn(renderer: &mut Renderer, view: &LookupView) -> Pixmap {
        let (w, h) = renderer.size();
        let snapshot = OverlaySnapshot {
            layer: Some("steno".into()),
            lookup: Some(view.clone()),
            ..OverlaySnapshot::default()
        };
        let mut pixmap = Pixmap::new(w, h).unwrap();
        renderer.draw(&snapshot, &mut pixmap.as_mut());
        pixmap
    }

    /// Whether `pixel` is a lit key's colour (an unlit pad is a dark grey, even dimmed a lit
    /// key is a bright colour)
    fn lit_pixel(pixel: tiny_skia::PremultipliedColorU8) -> bool {
        pixel.red().max(pixel.green()).max(pixel.blue()) > 60
    }

    /// Whether the key for `slot` is lit
    fn key_lit(renderer: &Renderer, pixmap: &Pixmap, slot: usize) -> bool {
        let key = renderer.keyboard.as_ref().unwrap().keys[slot];
        lit_pixel(
            pixmap
                .pixel((key.x + 2.0) as u32, (key.y + key.h / 2.0) as u32)
                .unwrap(),
        )
    }

    #[test]
    fn a_multi_stroke_lookup_lights_each_stroke_of_its_outline_in_turn() {
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        let view = playing("T/-D");
        // T is the left-hand T- (slot 1); -D is slot 20
        let (t, d) = (1, 20);
        let first = drawn(&mut renderer, &view);
        assert!(
            key_lit(&renderer, &first, t),
            "the first stroke lights first"
        );
        assert!(!key_lit(&renderer, &first, d), "and not the second yet");

        renderer.set_step(1);
        let second = drawn(&mut renderer, &view);
        assert!(key_lit(&renderer, &second, d), "then the second");
        assert!(!key_lit(&renderer, &second, t), "and the first goes dark");

        // It loops: a step past the end is the first again
        renderer.set_step(2);
        let again = drawn(&mut renderer, &view);
        assert_eq!(first.data(), again.data());
    }

    #[test]
    fn a_lookup_with_the_join_key_lights_it_on_the_continuation_stroke_only() {
        use crate::config::OverlayPlacement;
        use crate::steno::layout::Layout;
        // A join key drawn as the top half of S-
        let mut config = OverlayConfig::default();
        config.overlay_overrides.insert(
            "+".to_string(),
            OverlayPlacement::SplitKey {
                slot: "S-".to_string(),
                half: Half::Top,
            },
        );
        let layout = Layout::plover_with(&['+']).unwrap();
        let mut renderer = Renderer::with_layout(&config, 1, 900, layout.clone()).unwrap();
        let strokes = layout.parse_strokes_trimmed("ED/+-D").unwrap();
        let view = LookupView {
            query: "ended".into(),
            rows: vec![crate::steno::overlay::LookupRow {
                text: "ended".into(),
                outline: "ED/+-D".into(),
            }],
            hint: strokes[0],
            strokes,
            mode: LookupMode::Word,
        };
        assert_eq!(Renderer::lookup_strokes(&view).len(), 2);
        let join_lit = |renderer: &Renderer, pixmap: &Pixmap| {
            let rect = renderer.keyboard.as_ref().unwrap().extra[0];
            lit_pixel(
                pixmap
                    .pixel((rect.x + 2.0) as u32, (rect.y + rect.h / 2.0) as u32)
                    .unwrap(),
            )
        };
        let e = crate::steno::layout::slot_by_name("-E").unwrap();
        let first = drawn(&mut renderer, &view);
        assert!(key_lit(&renderer, &first, e), "ED starts with E");
        assert!(
            !join_lit(&renderer, &first),
            "no join key on the first stroke"
        );
        renderer.set_step(1);
        let second = drawn(&mut renderer, &view);
        assert!(join_lit(&renderer, &second), "+-D lights the join key");
        assert!(!key_lit(&renderer, &second, e), "and E goes dark");
        renderer.set_step(2);
        assert_eq!(first.data(), drawn(&mut renderer, &view).data(), "it loops");
    }

    #[test]
    fn a_single_stroke_lookup_is_static_whatever_the_step() {
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        let view = playing("KAPBD");
        let at_zero = drawn(&mut renderer, &view);
        renderer.set_step(1);
        let at_one = drawn(&mut renderer, &view);
        renderer.set_step(7);
        let at_seven = drawn(&mut renderer, &view);
        assert_eq!(at_zero.data(), at_one.data());
        assert_eq!(at_zero.data(), at_seven.data());
        assert_eq!(Renderer::lookup_strokes(&view).len(), 1);
    }

    #[test]
    fn a_daemon_that_sent_only_a_hint_still_lights_it() {
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        let mut view = playing("T");
        view.strokes.clear();
        assert_eq!(Renderer::lookup_strokes(&view), [view.hint]);
        let pixmap = drawn(&mut renderer, &view);
        assert!(key_lit(&renderer, &pixmap, 1));
        view.hint = 0;
        assert!(Renderer::lookup_strokes(&view).is_empty(), "expected none");
    }

    /// The brightest ink drawn in the columns `x0..x1`, above the query row (so only the results).
    /// Brightness, not alpha: a glyph's shadow is black, so it adds alpha but no light.
    fn ink(renderer: &Renderer, pixmap: &Pixmap, x0: f32, x1: f32) -> u8 {
        let above = (renderer.tape_bottom - renderer.line_height) as u32;
        (0..above)
            .flat_map(|y| (x0 as u32..x1 as u32).map(move |x| (x, y)))
            .filter_map(|(x, y)| pixmap.pixel(x, y))
            .map(|p| p.red().max(p.green()).max(p.blue()))
            .max()
            .unwrap_or(0)
    }

    #[test]
    fn the_outline_text_dims_the_strokes_not_being_shown_instead_of_bracketing_one() {
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        let view = playing("KAPBD/EUD");
        // the first stroke is "KAPBD" and the second "EUD", with a rule between them; the
        // strokes end at the paper's right edge, flush against the words
        let word = renderer.outline_units("KAPBD/EUD").unwrap().remove(0);
        // set the way `draw_line` sets it: smaller letters if it does not fit the paper at full size
        let paper = renderer.paper_right - renderer.paper_left;
        let tier = renderer.fit_tier(std::slice::from_ref(&word), paper);
        let (w1, w2) = (
            renderer.run_width(&word[0], tier),
            renderer.run_width(&word[1], tier),
        );
        let between = 2.0f32.mul_add(renderer.rule_space(), renderer.rule_thickness());
        let left = renderer.paper_right - (w1 + between + w2);
        let first = (left, left + w1);
        let second_x = left + w1 + between;
        let second = (second_x, second_x + w2);

        let at_zero = drawn(&mut renderer, &view);
        let (a, b) = (
            ink(&renderer, &at_zero, first.0, first.1),
            ink(&renderer, &at_zero, second.0, second.1),
        );
        assert!(a > 150, "the stroke being shown is full strength: {a}");
        assert!(
            u32::from(b) * 10 < u32::from(a) * 6,
            "the other is dimmed to about half: {b} against {a}"
        );

        renderer.set_step(1);
        let at_one = drawn(&mut renderer, &view);
        let (a, b) = (
            ink(&renderer, &at_one, first.0, first.1),
            ink(&renderer, &at_one, second.0, second.1),
        );
        assert!(b > 150, "now the second is full strength: {b}");
        assert!(
            u32::from(a) * 10 < u32::from(b) * 6,
            "and the first is dimmed: {a} against {b}"
        );
    }

    #[test]
    fn an_open_lookup_replaces_the_tape_and_lights_the_hinted_key() {
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        let (w, h) = renderer.size();
        let mut tape_only = OverlaySnapshot::default();
        tape_only.tape.push_back(tape_entry(1, "KAT", "\"cat\""));
        let mut with_lookup = OverlaySnapshot {
            lookup: Some(lookup_view()),
            ..tape_only.clone()
        };

        let mut tape_pixels = Pixmap::new(w, h).unwrap();
        renderer.draw(&tape_only, &mut tape_pixels.as_mut());
        let mut lookup_pixels = Pixmap::new(w, h).unwrap();
        renderer.draw(&with_lookup, &mut lookup_pixels.as_mut());
        assert_ne!(
            tape_pixels.data(),
            lookup_pixels.data(),
            "the lookup is drawn"
        );

        // The newest tape line sits just above the keyboard; with a lookup open that spot holds
        // the query row instead, so the tape's own text ("cat") is gone from its usual place
        let row = (renderer.tape_bottom - renderer.line_height) as u32;
        let words_x = renderer.words_left as u32;
        let region = |pixmap: &Pixmap| -> Vec<u8> {
            (words_x..words_x + 80)
                .flat_map(|x| {
                    // mid-line, where the letters are (the bigger text starts further down)
                    let p = pixmap
                        .pixel(x, row + (renderer.line_height / 2.0) as u32)
                        .unwrap();
                    [p.red(), p.green(), p.blue(), p.alpha()]
                })
                .collect()
        };
        assert_ne!(region(&tape_pixels), region(&lookup_pixels));

        // The hinted key (T-) is lit in the accent at full strength, as a held key is
        let t = renderer.keyboard.as_ref().unwrap().keys[1];
        let pixel = lookup_pixels
            .pixel((t.x + 2.0) as u32, (t.y + t.h / 2.0) as u32)
            .unwrap();
        assert_eq!(pixel.alpha(), 255);
        assert!(
            pixel.red() > pixel.blue(),
            "the left hand's amber accent, not the unlit key"
        );

        // Closing the lookup brings the tape back exactly as it was
        with_lookup.lookup = None;
        let mut after = Pixmap::new(w, h).unwrap();
        renderer.draw(&with_lookup, &mut after.as_mut());
        assert_eq!(tape_pixels.data(), after.data());
    }

    #[test]
    fn a_long_result_list_fills_the_whole_tape_area_up_to_the_top_margin() {
        use crate::steno::overlay::LookupRow;
        for height in [1080, 1440] {
            let mut renderer = Renderer::new(&OverlayConfig::default(), 1, height).unwrap();
            let (w, h) = renderer.size();
            let snapshot = OverlaySnapshot {
                layer: Some("steno".into()),
                lookup: Some(LookupView {
                    query: "ca".into(),
                    rows: (0..400)
                        .map(|i| LookupRow {
                            text: format!("cand{i}"),
                            outline: "KAPBD".into(),
                        })
                        .collect(),
                    hint: 0,
                    strokes: Vec::new(),
                    mode: LookupMode::Word,
                }),
                ..OverlaySnapshot::default()
            };
            let mut pixmap = Pixmap::new(w, h).unwrap();
            renderer.draw(&snapshot, &mut pixmap.as_mut());
            // Every line of the tape area but the query's own holds a result, the topmost one
            // starting at the margin; there is no ink above that margin
            let lit = |y0: u32, y1: u32| {
                (y0..y1).any(|y| (0..w).any(|x| pixmap.pixel(x, y).unwrap().alpha() > 0))
            };
            let top =
                (renderer.tape_lines() as f32).mul_add(-renderer.line_height, renderer.tape_bottom);
            assert!((0.0..14.0).contains(&top));
            for line in 0..renderer.tape_lines() {
                let y = (line as f32).mul_add(renderer.line_height, top);
                assert!(
                    lit(y as u32, (y + renderer.line_height) as u32),
                    "{height}: line {line} of {} holds a result",
                    renderer.tape_lines()
                );
            }
            assert!(!lit(0, 10), "{height}: ink above the top margin");
        }
    }

    #[test]
    fn several_single_word_results_stack_without_a_gap_between_them() {
        use crate::steno::overlay::LookupRow;
        // Multiple one-line candidates - plain word lookup's usual shape - used to have the
        // tape's leftover room spread out as extra gap *between every row*, reading as a wall
        // of blank lines separating otherwise related words. They should stack tight, one row
        // right after another, like a list; only a single result gets pushed up for breathing
        // room (covered by the preview tests, since there's no "gap between rows" to check).
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 1080).unwrap();
        let (w, h) = renderer.size();
        let row = |text: &str, outline: &str| LookupRow {
            text: text.into(),
            outline: outline.into(),
        };
        let snapshot = OverlaySnapshot {
            layer: Some("steno".into()),
            lookup: Some(LookupView {
                query: "cand".into(),
                rows: vec![
                    row("candy", "KAPBD"),
                    row("candle", "KAPBL"),
                    row("candid", "KAPBD/EUD"),
                    row("candidate", "KAPBD/TKAEUT"),
                    row("cane", "KAEUPB"),
                ],
                hint: 0,
                strokes: Vec::new(),
                mode: LookupMode::Word,
            }),
            ..OverlaySnapshot::default()
        };
        let mut pixmap = Pixmap::new(w, h).unwrap();
        renderer.draw(&snapshot, &mut pixmap.as_mut());

        let lit_in_row = |row_top: f32| {
            let y0 = row_top.max(0.0) as u32;
            let y1 = ((row_top + renderer.line_height).ceil() as u32).min(h);
            let x0 = renderer.words_left.max(0.0) as u32;
            let x1 = (renderer.words_right.ceil() as u32).min(w);
            (y0..y1)
                .flat_map(|y| (x0..x1).map(move |x| (x, y)))
                .filter_map(|(x, y)| pixmap.pixel(x, y))
                .any(|p| p.alpha() > 0)
        };

        // Five one-line results, stacked tight: the whole block is exactly 5 lines tall, right
        // above the query row. The row snug against the query is lit, as expected either way -
        // the real test is that nothing spills into the *sixth* line's worth of space: with the
        // old bug, gaps between the five rows push the block's top further up, lighting pixels
        // a full extra line above where a tightly-packed block of 5 would ever reach.
        let query_row_top = renderer.tape_bottom - renderer.line_height;
        assert!(
            lit_in_row(query_row_top - renderer.line_height),
            "the result closest to the query should be lit"
        );
        assert!(
            !lit_in_row(6.0f32.mul_add(-renderer.line_height, query_row_top)),
            "5 one-line results stacked with no gap take up exactly 5 lines - anything lit a 6th \
             line above the query means extra gap crept in between them"
        );
    }

    #[test]
    fn a_result_does_not_draw_on_the_query_row() {
        use crate::steno::overlay::LookupRow;
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        let (w, h) = renderer.size();

        // Same query, one with a result below it and one without: the query row itself (the
        // "LOOKUP" label, the typed text and its caret) should look identical either way. If a
        // result is drawn on top of that row instead of above it, this differs.
        let no_rows = OverlaySnapshot {
            lookup: Some(LookupView {
                query: "cand".into(),
                rows: vec![],
                hint: 0,
                strokes: Vec::new(),
                mode: LookupMode::Word,
            }),
            ..OverlaySnapshot::default()
        };
        let one_row = OverlaySnapshot {
            lookup: Some(LookupView {
                query: "cand".into(),
                rows: vec![LookupRow {
                    text: "candy".into(),
                    outline: "KAPBD".into(),
                }],
                hint: 0,
                strokes: Vec::new(),
                mode: LookupMode::Word,
            }),
            ..OverlaySnapshot::default()
        };

        let mut without = Pixmap::new(w, h).unwrap();
        renderer.draw(&no_rows, &mut without.as_mut());
        let mut with_one = Pixmap::new(w, h).unwrap();
        renderer.draw(&one_row, &mut with_one.as_mut());

        let query_row_top = (renderer.tape_bottom - renderer.line_height).max(0.0) as u32;
        let query_row_bottom = (renderer.tape_bottom.ceil() as u32).min(h);
        let row = |pixmap: &Pixmap| -> Vec<u8> {
            (query_row_top..query_row_bottom)
                .flat_map(|y| (0..w).map(move |x| (x, y)))
                .flat_map(|(x, y)| {
                    let p = pixmap.pixel(x, y).unwrap();
                    // Only the ink counts: a result's soft dark shadow may reach into this row
                    if u32::from(p.red()) + u32::from(p.green()) + u32::from(p.blue()) > 300 {
                        [p.red(), p.green(), p.blue(), p.alpha()]
                    } else {
                        [0; 4]
                    }
                })
                .collect()
        };
        assert_eq!(
            row(&without),
            row(&with_one),
            "the query row should be the same whether or not a result sits above it"
        );
    }

    #[test]
    fn a_wrapped_result_extends_upward_not_onto_the_row_below() {
        use crate::steno::overlay::LookupRow;
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        let (w, h) = renderer.size();

        // An outline too wide for one line, paired with a short word so only the strokes
        // column wraps. The wrapped second line has to land above the first, inside this row's
        // own budget - never downward onto the query row or the keyboard beneath it.
        let snapshot = OverlaySnapshot {
            lookup: Some(LookupView {
                query: "cand".into(),
                rows: vec![LookupRow {
                    text: "candy".into(),
                    outline: "KAPBD/TKEU/HRAOEUT/SRAOEUT/KAPBD/TKEU/HRAOEUT/SRAOEUT".into(),
                }],
                hint: 0,
                strokes: Vec::new(),
                mode: LookupMode::Word,
            }),
            ..OverlaySnapshot::default()
        };
        let mut pixmap = Pixmap::new(w, h).unwrap();
        renderer.draw(&snapshot, &mut pixmap.as_mut());

        let lit_in_row = |row_top: f32| {
            let y0 = row_top.max(0.0) as u32;
            let y1 = ((row_top + renderer.line_height).ceil() as u32).min(h);
            let x0 = renderer.paper_left.max(0.0) as u32;
            let x1 = w;
            (y0..y1)
                .flat_map(|y| (x0..x1).map(move |x| (x, y)))
                .filter_map(|(x, y)| pixmap.pixel(x, y))
                .any(|p| p.alpha() > 0)
        };

        let query_row_top = renderer.tape_bottom - renderer.line_height;
        let result_row_top = query_row_top - renderer.line_height;
        let wrap_row_top = result_row_top - renderer.line_height;
        assert!(
            lit_in_row(result_row_top),
            "the wrapped outline's first line should draw directly above the query"
        );
        assert!(
            lit_in_row(wrap_row_top),
            "a wrapped outline should continue upward, not be dropped"
        );
    }

    #[test]
    fn a_long_phrase_breaks_its_outline_and_words_on_the_same_lines() {
        use crate::steno::overlay::LookupRow;
        // The user's reported case: "I want to go to the store and buy cookies" wraps the word
        // column onto several lines; the outline column, being much narrower per word, used to
        // wrap independently and cram more words' worth of strokes onto its own "line 1" than
        // the word column showed there - 6 outlines over 4 words, confusing to read. Every line
        // in one column must show the same words as the matching line in the other.
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 1080).unwrap();
        let (w, h) = renderer.size();
        let snapshot = OverlaySnapshot {
            layer: Some("steno".into()),
            lookup: Some(LookupView {
                query: "i want to go to the store and buy cookies".into(),
                rows: vec![LookupRow {
                    text: "I want to go to the store and buy cookies".into(),
                    outline:
                        "EU / WAUPBT / TO / TKPWOE / TO / -T / STOR / APBD / PWEU / KAOBG/KEUS"
                            .into(),
                }],
                hint: 0,
                strokes: Vec::new(),
                mode: LookupMode::Phrase,
            }),
            ..OverlaySnapshot::default()
        };
        let mut pixmap = Pixmap::new(w, h).unwrap();
        renderer.draw(&snapshot, &mut pixmap.as_mut());

        let lit = |x0: u32, x1: u32, y0: f32, y1: f32| {
            (y0.max(0.0) as u32..(y1.ceil() as u32).min(h))
                .flat_map(|y| (x0..x1.min(w)).map(move |x| (x, y)))
                .filter_map(|(x, y)| pixmap.pixel(x, y))
                .any(|p| p.alpha() > 0)
        };
        let paper_left = renderer.paper_left as u32;
        let paper_right = renderer.paper_right as u32;
        let words_left = renderer.words_left as u32;
        let words_right = renderer.words_right as u32;
        let line_height = renderer.line_height;

        // Walk upward from the query row, one line at a time: as soon as both columns have gone
        // blank, the phrase's block is done. Any line in between where one column still has
        // something lit and the other doesn't is exactly the desync this guards against.
        let mut row_top = 2.0f32.mul_add(-line_height, renderer.tape_bottom); // above the query row
        let mut synced_lines = 0;
        for _ in 0..8 {
            let outline_lit = lit(paper_left, paper_right, row_top, row_top + line_height);
            let text_lit = lit(words_left, words_right, row_top, row_top + line_height);
            if !outline_lit && !text_lit {
                break;
            }
            assert_eq!(
                outline_lit, text_lit,
                "row at y={row_top} has outline_lit={outline_lit} but text_lit={text_lit} - \
                 the two columns disagree about which words are on this line"
            );
            synced_lines += 1;
            row_top -= line_height;
        }
        assert!(
            synced_lines > 1,
            "expected the phrase to wrap onto more than one line"
        );
    }

    #[test]
    fn a_long_query_keeps_its_end_visible() {
        let mut glyphs = GlyphCache::new(glyphs::load_font(None, glyphs::BOLD).unwrap(), 20.0);
        assert_eq!(tail_that_fits(&mut glyphs, "short", 500.0), "short");
        let long = "supercalifragilisticexpialidocious";
        let tail = tail_that_fits(&mut glyphs, long, 120.0);
        assert!(long.ends_with(tail) && tail.len() < long.len() && !tail.is_empty());
        assert!(glyphs.measure(tail) <= 120.0);
        // Nothing fits: no panic, and no endless loop
        assert_eq!(tail_that_fits(&mut glyphs, "wide", 0.0), "");
    }

    /// `OVERLAY_PREVIEW=/tmp/add.ppm cargo test preview_add -- --ignored`
    #[test]
    #[ignore = "writes an image for eyeballing"]
    fn preview_add() {
        use crate::steno::overlay::LookupRow;
        let path = std::env::var("OVERLAY_PREVIEW").expect("set OVERLAY_PREVIEW");
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 1080).unwrap();
        let (w, h) = renderer.size();
        let row = |text: &str, outline: &str| LookupRow {
            text: text.into(),
            outline: outline.into(),
        };
        let snapshot = OverlaySnapshot {
            layer: Some("steno".into()),
            lookup: Some(LookupView {
                query: "Conflict".into(),
                rows: vec![
                    row("vase", "SRAUZ"),
                    row("vase", "SWRAEUZ"),
                    row("", "Add (stroke outline)"),
                ],
                hint: crate::steno::layout::parse_stroke("SRAUZ").unwrap(),
                strokes: Vec::new(),
                mode: LookupMode::Add,
            }),
            ..OverlaySnapshot::default()
        };
        let mut pixmap = Pixmap::new(w, h).unwrap();
        renderer.draw(&snapshot, &mut pixmap.as_mut());
        let mut out = format!("P6 {w} {h} 255\n").into_bytes();
        for (i, px) in pixmap.data().as_chunks::<4>().0.iter().enumerate() {
            let (row, col) = (i as u32 / w, i as u32 % w);
            let backdrop = [70 + row * 50 / h, 60 + col * 40 / w, 100 + row * 60 / h];
            for (c, back) in px[..3].iter().zip(backdrop) {
                out.push(c + (back * (255 - u32::from(px[3])) / 255) as u8);
            }
        }
        std::fs::write(path, out).unwrap();
    }

    /// Writes a frame with a lookup open, to look at it:
    /// `OVERLAY_PREVIEW=/tmp/lookup.ppm cargo test preview_lookup -- --ignored`
    #[test]
    #[ignore = "writes an image for eyeballing"]
    fn preview_lookup() {
        use crate::steno::overlay::LookupRow;
        let path = std::env::var("OVERLAY_PREVIEW").expect("set OVERLAY_PREVIEW");
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 1080).unwrap();
        let (w, h) = renderer.size();
        let row = |text: &str, outline: &str| LookupRow {
            text: text.into(),
            outline: outline.into(),
        };
        let snapshot = OverlaySnapshot {
            layer: Some("steno".into()),
            lookup: Some(LookupView {
                query: "cand".into(),
                rows: vec![
                    row("candy", "KAPBD"),
                    row("candle", "KAPBL"),
                    row("candid", "KAPBD/EUD"),
                    row("candidate", "KAPBD/TKAEUT"),
                    row("cane", "KAEUPB"),
                ],
                hint: crate::steno::layout::parse_stroke("KAPBD").unwrap(),
                strokes: Vec::new(),
                mode: LookupMode::Word,
            }),
            ..OverlaySnapshot::default()
        };
        let mut pixmap = Pixmap::new(w, h).unwrap();
        renderer.draw(&snapshot, &mut pixmap.as_mut());
        let mut out = format!("P6 {w} {h} 255\n").into_bytes();
        for (i, px) in pixmap.data().as_chunks::<4>().0.iter().enumerate() {
            let (row, col) = (i as u32 / w, i as u32 % w);
            let backdrop = [70 + row * 50 / h, 60 + col * 40 / w, 100 + row * 60 / h];
            for (c, back) in px[..3].iter().zip(backdrop) {
                out.push(c + (back * (255 - u32::from(px[3])) / 255) as u8);
            }
        }
        std::fs::write(path, out).unwrap();
    }

    /// Scratch preview with a long translation whose word side wraps far more than its
    /// outline side, to eyeball the per-row gap and the tight within-row spacing by hand.
    /// `OVERLAY_PREVIEW=/tmp/lookup3.ppm cargo test preview_lookup_long -- --ignored`
    #[test]
    #[ignore = "writes an image for eyeballing"]
    fn preview_lookup_long() {
        use crate::steno::overlay::LookupRow;
        let path = std::env::var("OVERLAY_PREVIEW").expect("set OVERLAY_PREVIEW");
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 1080).unwrap();
        let (w, h) = renderer.size();
        let snapshot = OverlaySnapshot {
            layer: Some("steno".into()),
            lookup: Some(LookupView {
                query: "cand".into(),
                rows: vec![
                    LookupRow {
                        text: "candidate".into(),
                        outline: "KAPBD/TKAEUT".into(),
                    },
                    LookupRow {
                        text: "I hope you dont store this translation per key".into(),
                        outline: "KAPBD".into(),
                    },
                    LookupRow {
                        text: "I want to go to the store and buy cookies".into(),
                        outline:
                            "EU / WAUPBT / TO / TKPWOE / TO / -T / STOR / APBD / PWEU / KAOBG/KEUS"
                                .into(),
                    },
                    LookupRow {
                        text: "candy".into(),
                        outline: "KAPBD".into(),
                    },
                ],
                hint: crate::steno::layout::parse_stroke("KAPBD").unwrap(),
                strokes: Vec::new(),
                mode: LookupMode::Phrase,
            }),
            ..OverlaySnapshot::default()
        };
        let mut pixmap = Pixmap::new(w, h).unwrap();
        renderer.draw(&snapshot, &mut pixmap.as_mut());
        let mut out = format!("P6 {w} {h} 255\n").into_bytes();
        for (i, px) in pixmap.data().as_chunks::<4>().0.iter().enumerate() {
            let (row, col) = (i as u32 / w, i as u32 % w);
            let backdrop = [70 + row * 50 / h, 60 + col * 40 / w, 100 + row * 60 / h];
            for (c, back) in px[..3].iter().zip(backdrop) {
                out.push(c + (back * (255 - u32::from(px[3])) / 255) as u8);
            }
        }
        std::fs::write(path, out).unwrap();
    }

    /// Scratch preview of the "ENGINE RESOLVER" label, the longest of the three, to check it
    /// fits the strokes column. `OVERLAY_PREVIEW=/tmp/lookup6.ppm cargo test preview_lookup_stroke -- --ignored`
    #[test]
    #[ignore = "writes an image for eyeballing"]
    fn preview_lookup_stroke() {
        use crate::steno::overlay::LookupRow;
        let path = std::env::var("OVERLAY_PREVIEW").expect("set OVERLAY_PREVIEW");
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 1080).unwrap();
        let (w, h) = renderer.size();
        let row = |text: &str, outline: &str| LookupRow {
            text: text.into(),
            outline: outline.into(),
        };
        let snapshot = OverlaySnapshot {
            layer: Some("steno".into()),
            lookup: Some(LookupView {
                query: "KAPBD/TKEU".into(),
                rows: vec![
                    row("\u{2192} \"candy\"", "KAPBD/TKEU"),
                    row("\u{2192} \"candidate\"", "KAPBD/TKAEUT"),
                    row("\u{2192} \"candle\"", "KAPBL/TKEU"),
                    row("\u{2192} \"can\"", "KAPB/TKEU"),
                ],
                hint: crate::steno::layout::parse_stroke("KAPBD").unwrap(),
                strokes: Vec::new(),
                mode: LookupMode::Stroke,
            }),
            ..OverlaySnapshot::default()
        };
        let mut pixmap = Pixmap::new(w, h).unwrap();
        renderer.draw(&snapshot, &mut pixmap.as_mut());
        let mut out = format!("P6 {w} {h} 255\n").into_bytes();
        for (i, px) in pixmap.data().as_chunks::<4>().0.iter().enumerate() {
            let (row, col) = (i as u32 / w, i as u32 % w);
            let backdrop = [70 + row * 50 / h, 60 + col * 40 / w, 100 + row * 60 / h];
            for (c, back) in px[..3].iter().zip(backdrop) {
                out.push(c + (back * (255 - u32::from(px[3])) / 255) as u8);
            }
        }
        std::fs::write(path, out).unwrap();
    }

    #[test]
    fn translations_drop_the_tape_quotes() {
        let text = |text: &str| Renderer::tape_entry_text(&tape_entry(1, "T", text), "~");
        assert_eq!(text("\"the\""), "the");
        assert_eq!(text("-3 \"the\""), "-3 the");
        assert_eq!(text("KC_A KC_B"), "KC_A KC_B");
    }

    #[test]
    fn what_a_later_stroke_took_back_and_the_counts_are_grey() {
        let hub = crate::steno::overlay::OverlayHub::default();
        hub.push_stroke(1, "\" city\"".into(), false);
        hub.push_stroke(2, "-1 \"ies\"".into(), false);
        hub.push_stroke(4, "? \" KAT\"".into(), true);
        hub.push_stroke(8, "-4 \"\"".into(), false);
        let tape = hub.snapshot().tape;
        let runs = |i: usize| Renderer::tape_entry_runs(&tape[i], "~");
        let (n, g) = (Ink::Normal, Ink::Gone);
        assert_eq!(runs(0), [(" cit".to_owned(), n), ("y".to_owned(), g)]);
        assert_eq!(runs(1), [("-1".to_owned(), g), (" ies".to_owned(), n)]);
        // The miss was undone whole: its `?` is grey
        assert_eq!(runs(2), [("?".to_owned(), g)]);
        assert_eq!(runs(3), [("-4".to_owned(), g), (" ".to_owned(), n)]);
    }

    #[test]
    fn an_outline_mode_line_draws_only_what_it_resolves_to_not_the_notation_again() {
        let hub = crate::steno::overlay::OverlayHub::default();
        hub.push_stroke(1, "\"NAT\"  => national".into(), false);
        hub.mark_outline(1, false);
        let tape = hub.snapshot().tape;
        assert_eq!(tape[0].outline, Some(false));
        let runs = Renderer::tape_entry_runs(&tape[0], "~");
        assert_eq!(runs, [("=> national".to_owned(), Ink::Resolved)]);
        // A line the mode did not take is drawn as ever
        hub.push_stroke(2, "\" cat\"".into(), false);
        let tape = hub.snapshot().tape;
        assert_eq!(
            Renderer::tape_entry_runs(&tape[1], "~"),
            [(" cat".to_owned(), Ink::Normal)]
        );
    }

    #[test]
    fn what_an_outline_mode_stroke_resolves_to_is_its_own_colour() {
        let hub = crate::steno::overlay::OverlayHub::default();
        hub.push_stroke(1, "\"NAT\"  => national".into(), false);
        let tape = hub.snapshot().tape;
        let runs = Renderer::tape_entry_runs(&tape[0], "~");
        assert_eq!(
            runs,
            [
                ("NAT".to_owned(), Ink::Normal),
                ("  ".to_owned(), Ink::Normal),
                ("=> national".to_owned(), Ink::Resolved)
            ]
        );
        let theme = Theme::default();
        assert!(theme.resolved != theme.hint && theme.resolved != theme.gone);
    }

    #[test]
    fn a_suggestion_is_its_own_colour_not_the_grey_of_taken_back_text() {
        let hub = crate::steno::overlay::OverlayHub::default();
        hub.push_stroke(1, "\" I want\"  2>EUPB".into(), false);
        let tape = hub.snapshot().tape;
        let runs = Renderer::tape_entry_runs(&tape[0], "~");
        assert_eq!(
            runs,
            [
                (" I want".to_owned(), Ink::Normal),
                ("  2>EUPB".to_owned(), Ink::Hint)
            ]
        );
        assert_ne!(Theme::default().hint, Theme::default().gone);
    }

    /// The group number of each key in `stroke`'s run, with `-` and ungrouped keys as `None`
    fn groups_of(renderer: &Renderer, stroke: &str) -> Vec<(char, Option<u32>)> {
        let bits = renderer.layout.parse_stroke(stroke).unwrap();
        renderer
            .stroke_run(bits)
            .iter()
            .map(|k| (k.ch, k.pair))
            .collect()
    }

    #[test]
    fn the_default_layout_groups_keys_in_todays_pairs() {
        let renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        let g = groups_of(&renderer, "TKPWAO*EUFRDZ");
        let group = |ch: char, n: usize| g.iter().filter(|(c, _)| *c == ch).nth(n).unwrap().1;
        assert_eq!(group('T', 0), group('K', 0));
        assert_eq!(group('P', 0), group('W', 0));
        assert_eq!(group('A', 0), group('O', 0));
        assert_eq!(group('F', 0), group('R', 0));
        assert_eq!(group('D', 0), group('Z', 0));
        assert_ne!(group('T', 0), group('P', 0));
        assert_eq!(group('*', 0), None);
    }

    #[test]
    fn config_can_group_keys_as_a_trio() {
        let mut config = OverlayConfig::default();
        for name in ["S-", "T-", "K-"] {
            config.key_groups.insert(name.into(), 50);
        }
        let renderer = Renderer::with_layout(&config, 1, 900, Layout::plover()).unwrap();
        let g = groups_of(&renderer, "STKPW");
        let groups: Vec<_> = g.iter().map(|(_, p)| *p).collect();
        assert_eq!(&groups[..3], &[Some(50), Some(50), Some(50)]);
        // `P W` is untouched
        assert_eq!(groups[3], groups[4]);
        assert_ne!(groups[3], Some(50));
        // A key name that does not exist is ignored, not fatal
        config.key_groups.insert("nonsense".into(), 1);
        assert!(Renderer::with_layout(&config, 1, 900, Layout::plover()).is_ok());
    }

    #[test]
    fn an_extra_key_inherits_its_slots_group_unless_config_overrides_it() {
        use crate::config::OverlayPlacement;
        let mut config = OverlayConfig::default();
        config.overlay_overrides.insert(
            "+".into(),
            OverlayPlacement::SplitKey {
                slot: "T-".into(),
                half: Half::Top,
            },
        );
        let renderer = Renderer::with_layout(&config, 1, 900, test_layout_with_join()).unwrap();
        let g = groups_of(&renderer, "+TK");
        assert_eq!(g[0].1, g[1].1);
        assert_eq!(g[1].1, g[2].1);
        assert!(g[0].1.is_some());

        config.key_groups.insert("join".into(), 77);
        let renderer = Renderer::with_layout(&config, 1, 900, test_layout_with_join()).unwrap();
        let g = groups_of(&renderer, "+TK");
        assert_eq!(g[0].1, Some(77));
        assert_ne!(g[0].1, g[1].1);
    }

    #[test]
    fn an_extra_keys_colour_group_comes_from_config_and_defaults_to_misc() {
        let layout = || test_layout_with_join();
        let plain = Renderer::with_layout(&OverlayConfig::default(), 1, 900, layout()).unwrap();
        let bits = plain.layout.parse_stroke("+K").unwrap();
        assert_eq!(
            plain.stroke_run(bits)[0].color,
            plain.theme.accent(KeyGroup::Misc)
        );

        for (color, group) in [
            (KeyColor::Left, KeyGroup::LeftHand),
            (KeyColor::Vowel, KeyGroup::Vowel),
            (KeyColor::Right, KeyGroup::RightHand),
        ] {
            let mut config = OverlayConfig::default();
            config.extra_colors.insert("+".into(), color);
            let renderer = Renderer::with_layout(&config, 1, 900, layout()).unwrap();
            assert_eq!(
                renderer.stroke_run(bits)[0].color,
                renderer.theme.accent(group)
            );
        }
    }

    #[test]
    fn hidden_parts_are_not_drawn_but_the_rest_is() {
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        let (w, h) = renderer.size();
        let mut snapshot = OverlaySnapshot {
            chord: 0b1,
            held: 0b1,
            ..OverlaySnapshot::default()
        };
        snapshot.tape.push_back(tape_entry(1, "KAT", "\"cat\""));
        let draw = |renderer: &mut Renderer, snapshot: &OverlaySnapshot, view: ViewState| {
            let mut pixels = Pixmap::new(w, h).unwrap();
            renderer.draw_view(snapshot, view, &mut pixels.as_mut());
            pixels
        };
        let no_tape = ViewState {
            tape_hidden: true,
            ..ViewState::default()
        };
        let no_keyboard = ViewState {
            keyboard_hidden: true,
            ..ViewState::default()
        };
        let nothing = ViewState {
            tape_hidden: true,
            keyboard_hidden: true,
            ..ViewState::default()
        };
        let shown = draw(&mut renderer, &snapshot, ViewState::default());
        assert_ne!(shown.data(), draw(&mut renderer, &snapshot, no_tape).data());
        assert_ne!(
            shown.data(),
            draw(&mut renderer, &snapshot, no_keyboard).data()
        );
        // With the tape hidden it draws what a snapshot with no tape does
        let mut bare = snapshot.clone();
        bare.tape.clear();
        bare.chord = 0;
        let mut bare_with_keys = bare.clone();
        bare_with_keys.held = snapshot.held;
        assert_eq!(
            draw(&mut renderer, &snapshot, no_tape).data(),
            draw(&mut renderer, &bare_with_keys, no_tape).data()
        );
        // Both hidden and no lookup: a fully transparent canvas
        assert!(draw(&mut renderer, &snapshot, nothing)
            .data()
            .iter()
            .all(|byte| *byte == 0));
        // An open lookup still draws with everything else hidden
        let looking = OverlaySnapshot {
            lookup: Some(lookup_view()),
            ..snapshot
        };
        assert!(draw(&mut renderer, &looking, nothing)
            .data()
            .iter()
            .any(|byte| *byte != 0));
    }

    // ---- merged keys ----

    fn keys_drawn(config: &OverlayConfig, stroke: &str, held: bool) -> (Renderer, Pixmap) {
        use crate::steno::layout::parse_stroke;
        let mut renderer = Renderer::new(config, 1, 900).unwrap();
        let (w, h) = renderer.size();
        let mut pixmap = Pixmap::new(w, h).unwrap();
        let bits = parse_stroke(stroke).unwrap();
        let snapshot = OverlaySnapshot {
            layer: Some("steno".into()),
            // Not `held`: these keys are up while another of the stroke is still down
            held: if held {
                bits
            } else {
                parse_stroke("-Z").unwrap()
            },
            chord: bits | parse_stroke("-Z").unwrap(),
            ..OverlaySnapshot::default()
        };
        renderer.draw(&snapshot, &mut pixmap.as_mut());
        (renderer, pixmap)
    }

    fn alpha_at(pixmap: &Pixmap, x: f32, y: f32) -> u8 {
        pixmap.pixel(x as u32, y as u32).unwrap().alpha()
    }

    /// The middle of the gap between two side by side keys
    fn gap_between(a: Rect, b: Rect) -> (f32, f32) {
        ((a.x + a.w + b.x) / 2.0, a.y + a.h / 2.0)
    }

    #[test]
    fn a_whole_group_held_fuses_its_keys_and_fills_the_gaps() {
        // T P H: the standard N
        let (renderer, merged) = keys_drawn(&OverlayConfig::default(), "TPH", true);
        let keys = renderer.keyboard.as_ref().unwrap().keys;
        for (a, b) in [(1, 3), (3, 5)] {
            let (x, y) = gap_between(keys[a], keys[b]);
            assert!(
                alpha_at(&merged, x, y) > 250,
                "gap {a}-{b} filled when merged"
            );
        }
        // Merging off: the same keys lit one by one leave the gap between them dark
        let off = OverlayConfig {
            merge_keys: false,
            ..OverlayConfig::default()
        };
        let (_, apart) = keys_drawn(&off, "TPH", true);
        let (x, y) = gap_between(keys[1], keys[3]);
        assert!(alpha_at(&apart, x, y) < 150, "{}", alpha_at(&apart, x, y));
        // ...and so with the built-in groups turned off
        let no_defaults = OverlayConfig {
            merge_defaults: false,
            ..OverlayConfig::default()
        };
        let (_, apart) = keys_drawn(&no_defaults, "TPH", true);
        assert!(alpha_at(&apart, x, y) < 150);
    }

    #[test]
    fn a_partial_press_lights_only_its_own_keys_and_fuses_what_is_whole() {
        let (renderer, pixmap) = keys_drawn(&OverlayConfig::default(), "TP", true);
        let keys = renderer.keyboard.as_ref().unwrap().keys;
        // T P is F: fused; H beside it is not lit and its gap to P stays dark
        let (x, y) = gap_between(keys[1], keys[3]);
        assert!(alpha_at(&pixmap, x, y) > 250);
        let (x, y) = gap_between(keys[3], keys[5]);
        assert!(alpha_at(&pixmap, x, y) < 150);
        let h = keys[5];
        let unlit = pixmap
            .pixel((h.x + h.w / 2.0) as u32, (h.y + 4.0) as u32)
            .unwrap();
        assert!(unlit.red() < 100, "H is not lit");
        // T alone is no group
        let (renderer, one) = keys_drawn(&OverlayConfig::default(), "T", true);
        let keys = renderer.keyboard.as_ref().unwrap().keys;
        let (x, y) = gap_between(keys[1], keys[3]);
        assert!(alpha_at(&one, x, y) < 150);
    }

    #[test]
    fn the_biggest_group_wins_when_one_holds_another() {
        // T K P W fuses as G (one block), not as T K and P W or T P and so on: the gap between
        // the two columns is filled at both rows
        let (renderer, pixmap) = keys_drawn(&OverlayConfig::default(), "TKPW", true);
        let keys = renderer.keyboard.as_ref().unwrap().keys;
        let (x, y) = gap_between(keys[1], keys[3]);
        assert!(alpha_at(&pixmap, x, y) > 250);
        let (x, y) = gap_between(keys[2], keys[4]);
        assert!(alpha_at(&pixmap, x, y) > 250);
        // ...and the seam between T and K is filled too (they are one shape)
        let (t, k) = (keys[1], keys[2]);
        assert!(alpha_at(&pixmap, t.x + t.w / 2.0, f32::midpoint(t.bottom(), k.y)) > 250);
    }

    #[test]
    fn a_stroke_in_progress_dims_the_fused_shape_and_a_held_one_does_not() {
        let (renderer, dim) = keys_drawn(&OverlayConfig::default(), "TPH", false);
        let t = renderer.keyboard.as_ref().unwrap().keys[1];
        let (_, held) = keys_drawn(&OverlayConfig::default(), "TPH", true);
        let (x, y) = (t.x + 3.0, t.y + t.h / 2.0);
        assert!(alpha_at(&dim, x, y) < alpha_at(&held, x, y));
        let (gx, gy) = gap_between(t, renderer.keyboard.as_ref().unwrap().keys[3]);
        assert!(
            alpha_at(&dim, gx, gy) > 100,
            "still fused while only in the stroke"
        );
    }

    #[test]
    fn a_paddle_pair_is_one_wide_paddle_with_a_quarter_pipe_at_each_bottom_corner() {
        let config = OverlayConfig {
            merges: vec![crate::config::KeyMerge {
                keys: vec!["A-".into(), "O-".into()],
                label: Some("AO".into()),
                enabled: true,
                bridge: false,
            }],
            ..OverlayConfig::default()
        };
        let (renderer, pixmap) = keys_drawn(&config, "AO", true);
        let (a, o) = {
            let keys = renderer.keyboard.as_ref().unwrap().keys;
            (keys[7], keys[8])
        };
        let bottom = a.bottom();
        // The flat bottom runs through the middle, where two half circles would have dipped away
        let mid = (a.x + a.w + o.x) / 2.0;
        assert!(
            alpha_at(&pixmap, mid, bottom - 2.0) > 250,
            "flat bottom between the paddles"
        );
        assert!(alpha_at(&pixmap, mid, a.y + a.h / 2.0) > 250);
        // The outer bottom corners are rounded off
        assert!(
            alpha_at(&pixmap, a.x + 1.0, bottom - 2.0) < 100,
            "only the rim reaches it"
        );
        assert!(alpha_at(&pixmap, o.x + o.w - 2.0, bottom - 2.0) < 100);
        // Unmerged, the paddles each have their own round end and a dip between them
        let off = OverlayConfig {
            merge_keys: false,
            ..OverlayConfig::default()
        };
        let (_, apart) = keys_drawn(&off, "AO", true);
        assert!(alpha_at(&apart, mid, bottom - 2.0) < 150);
    }

    /// The left-index join key: its own tall column between the left hand and the star.
    fn join_column_config() -> OverlayConfig {
        let mut config = OverlayConfig {
            extra_keys: vec!['+'],
            width: 560,
            ..OverlayConfig::default()
        };
        config.overlay_overrides.insert(
            "+".to_string(),
            crate::config::OverlayPlacement::ColumnBefore("*".to_string()),
        );
        config
    }

    fn join_column_drawn(config: &OverlayConfig, stroke: &str) -> (Renderer, Pixmap) {
        let layout = crate::steno::layout::Layout::plover_with(&config.extra_keys).unwrap();
        let mut renderer = Renderer::with_layout(config, 1, 900, layout.clone()).unwrap();
        let (w, h) = renderer.size();
        let mut pixmap = Pixmap::new(w, h).unwrap();
        let bits = layout.parse_stroke(stroke).unwrap();
        let snapshot = OverlaySnapshot {
            layer: Some("steno".into()),
            held: bits,
            chord: bits,
            ..OverlaySnapshot::default()
        };
        renderer.draw(&snapshot, &mut pixmap.as_mut());
        (renderer, pixmap)
    }

    #[test]
    fn a_join_key_in_its_own_column_lights_over_its_whole_height_and_nothing_else_does() {
        let config = join_column_config();
        let (renderer, lit) = join_column_drawn(&config, "+TEBGS");
        let (_, dark) = join_column_drawn(&config, "TEBGS");
        let kb = renderer.keyboard.as_ref().unwrap();
        let join = kb.extra[0];
        let star = kb.keys[9];
        let at = |pixmap: &Pixmap, rect: Rect, fy: f32| {
            let p = pixmap
                .pixel(
                    (rect.x + rect.w / 2.0) as u32,
                    rect.h.mul_add(fy, rect.y) as u32,
                )
                .unwrap();
            (p.red(), p.green(), p.blue())
        };
        // Lit at the top, the middle and the bottom of the tall key, and different from unlit
        for fy in [0.25, 0.5, 0.75] {
            assert_ne!(at(&lit, join, fy), at(&dark, join, fy), "at {fy}");
        }
        // The star is not lit by it, and the same lit or not
        assert_eq!(at(&lit, star, 0.3), at(&dark, star, 0.3));
        // Both lit: join and star
        let (_, both) = join_column_drawn(&config, "+*");
        assert_ne!(at(&both, join, 0.5), at(&dark, join, 0.5));
        assert_ne!(at(&both, star, 0.5), at(&dark, star, 0.5));
        // The tall key is shaped like the star: soft at the top corner, round at the bottom
        assert!(
            alpha_at(&lit, join.x + 1.0, join.y) < 128,
            "soft top corner"
        );
        assert_eq!(
            alpha_at(&lit, join.x + 1.0, join.bottom() - 3.0),
            0,
            "round bottom"
        );
    }

    #[test]
    fn the_join_column_names_its_stroke_in_the_tape_and_the_keyboard_has_no_badge_row() {
        let config = join_column_config();
        let (renderer, _) = join_column_drawn(&config, "TEBGS");
        let kb = renderer.keyboard.as_ref().unwrap();
        // The # bar is the top of the diagram: nothing but the keys above the thumbs
        assert!(kb.extra[0].y > kb.keys[22].y);
        assert_eq!(
            renderer
                .stroke_run(1 << renderer.layout.extra_start())
                .len(),
            1
        );
    }

    /// Writes the join column as PPMs to `$OVERLAY_PREVIEW_DIR`:
    /// `OVERLAY_PREVIEW_DIR=<dir> cargo test --lib preview_join_column -- --ignored`
    #[test]
    #[ignore = "writes images for eyeballing"]
    fn preview_join_column() {
        let dir = std::env::var("OVERLAY_PREVIEW_DIR").expect("set OVERLAY_PREVIEW_DIR");
        let config = join_column_config();
        for (name, stroke) in [
            ("join", "+TEBGS"),
            ("join-star", "+*"),
            ("s-tall", "SAT"),
            ("idle", "-T"),
            ("tpr", "+TPHR*EUFPLT"),
        ] {
            let (renderer, pixmap) = join_column_drawn(&config, stroke);
            let (w, h) = renderer.size();
            let kb = renderer.keyboard.as_ref().unwrap();
            let top = (kb.keys[22].y - 10.0) as u32;
            let mut out = format!("P6 {w} {} 255\n", h - top).into_bytes();
            for px in pixmap
                .data()
                .as_chunks::<4>()
                .0
                .iter()
                .skip((top * w) as usize)
            {
                for c in &px[..3] {
                    out.push(c + (60 * (255 - u32::from(px[3])) / 255) as u8);
                }
            }
            std::fs::write(format!("{dir}/{name}.ppm"), out).unwrap();
        }
    }

    /// Writes the merged shapes as PPMs to `$OVERLAY_PREVIEW_DIR`:
    /// `OVERLAY_PREVIEW_DIR=/tmp/m cargo test preview_merge -- --ignored`
    #[test]
    #[ignore = "writes images for eyeballing"]
    fn preview_merge() {
        let dir = std::env::var("OVERLAY_PREVIEW_DIR").expect("set OVERLAY_PREVIEW_DIR");
        let config = OverlayConfig {
            merges: vec![
                crate::config::KeyMerge {
                    keys: vec!["A-".into(), "O-".into()],
                    label: Some("AO".into()),
                    enabled: true,
                    bridge: false,
                },
                crate::config::KeyMerge {
                    keys: vec!["-E".into(), "-U".into()],
                    label: Some("EU".into()),
                    enabled: true,
                    bridge: false,
                },
            ],
            width: 560,
            ..OverlayConfig::default()
        };
        for stroke in [
            "KW", "-BGS", "-FRPB", "AO", "-EU", "SR", "KR", "STKPWHR", "SKR", "TKPH", "SKWR",
            "TPH-PB",
        ] {
            let (renderer, pixmap) = keys_drawn(&config, stroke, true);
            let (w, h) = renderer.size();
            let kb = renderer.keyboard.as_ref().unwrap();
            let top = (kb.keys[22].y - 10.0) as u32;
            let mut out = format!("P6 {w} {} 255\n", h - top).into_bytes();
            for px in pixmap
                .data()
                .as_chunks::<4>()
                .0
                .iter()
                .skip((top * w) as usize)
            {
                for c in &px[..3] {
                    out.push(c + (60 * (255 - u32::from(px[3])) / 255) as u8);
                }
            }
            std::fs::write(format!("{dir}/{stroke}.ppm"), out).unwrap();
        }
    }

    /// How long one redraw takes, by frame. Not a test of anything:
    /// `cargo test --release --lib redraw_time -- --ignored --nocapture`.
    #[test]
    #[ignore = "a timing, not a check"]
    fn redraw_time() {
        for scale in [1, 2] {
            let mut renderer = Renderer::new(&OverlayConfig::default(), scale, 1440).unwrap();
            let (w, h) = renderer.size();
            let mut pixmap = Pixmap::new(w, h).unwrap();
            let mut tape = std::collections::VecDeque::new();
            for n in 0..40 {
                tape.push_back(tape_entry(n + 1, "KAT", "category "));
            }
            let frame = |chord: u32, held: u32, with_tape: bool| OverlaySnapshot {
                chord,
                held,
                tape: if with_tape {
                    tape.clone()
                } else {
                    std::collections::VecDeque::default()
                },
                ..OverlaySnapshot::default()
            };
            let frames = [
                ("idle, empty tape", frame(0, 0, false)),
                ("idle, full tape", frame(0, 0, true)),
                ("one key held", frame(0b1, 0b1, true)),
                ("three keys held", frame(0b1011, 0b1011, true)),
                ("six keys, two let go", frame(0b11_1111, 0b11_0011, true)),
            ];
            for (name, snapshot) in frames {
                renderer.draw(&snapshot, &mut pixmap.as_mut());
                let runs = 300;
                let started = std::time::Instant::now();
                for _ in 0..runs {
                    renderer.draw(&snapshot, &mut pixmap.as_mut());
                }
                println!("{w}x{h} @{scale}x {name}: {:?}", started.elapsed() / runs);
            }
        }
    }
    /// The pictures kept between frames never show a frame that was already replaced: whatever
    /// was drawn before, a frame comes out exactly as from a renderer that has drawn nothing.
    #[test]
    fn a_frame_is_the_same_whatever_was_drawn_before_it() {
        let tape = |texts: &[&str]| -> std::collections::VecDeque<TapeEntry> {
            texts
                .iter()
                .enumerate()
                .map(|(n, text)| tape_entry(n as u64 + 1, "KAT", text))
                .collect()
        };
        let mut changed = tape(&["one ", "two ", "three "]);
        changed[1].repeats = 3;
        changed[0].gone = vec![[0, 2]];
        let frames = [
            OverlaySnapshot {
                tape: tape(&["one ", "two ", "three "]),
                ..OverlaySnapshot::default()
            },
            // An entry that changed in place (a repeat count, what a later stroke took back)
            OverlaySnapshot {
                tape: changed,
                ..OverlaySnapshot::default()
            },
            // A stroke being pressed pushes the lines up
            OverlaySnapshot {
                tape: tape(&["one ", "two ", "three "]),
                chord: 0b1011,
                held: 0b11,
                ..OverlaySnapshot::default()
            },
            OverlaySnapshot {
                tape: tape(&["one ", "two ", "three ", "four "]),
                chord: 0b1_0000_1000,
                held: 0b1000,
                ..OverlaySnapshot::default()
            },
            OverlaySnapshot::default(),
        ];
        let draw = |renderer: &mut Renderer, frame: &OverlaySnapshot| {
            let (w, h) = renderer.size();
            let mut pixmap = Pixmap::new(w, h).unwrap();
            renderer.draw(frame, &mut pixmap.as_mut());
            pixmap.data().to_vec()
        };
        let mut worn = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        for _round in 0..2 {
            for (n, frame) in frames.iter().enumerate() {
                let fresh = draw(
                    &mut Renderer::new(&OverlayConfig::default(), 1, 900).unwrap(),
                    frame,
                );
                assert!(
                    draw(&mut worn, frame) == fresh,
                    "frame {n} differs from a fresh draw"
                );
            }
        }
    }

    /// Lines are written in the theory's notation once it is set: the picture of them kept
    /// from before is not laid down again.
    #[test]
    fn setting_the_notation_draws_the_tape_again() {
        let mut renderer = Renderer::new(&OverlayConfig::default(), 1, 900).unwrap();
        let frame = OverlaySnapshot {
            tape: std::iter::once(tape_entry(1, "KAT", "cat ")).collect(),
            ..OverlaySnapshot::default()
        };
        let (w, h) = renderer.size();
        let mut pixmap = Pixmap::new(w, h).unwrap();
        renderer.draw(&frame, &mut pixmap.as_mut());
        let before = renderer.layers.epoch;
        renderer.set_notation(None);
        assert!(renderer.layers.epoch > before);
    }
}
