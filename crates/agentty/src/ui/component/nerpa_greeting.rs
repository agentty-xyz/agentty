//! Animated pixel-art Baikal seal greeting that decorates an empty session
//! transcript: it leaps out of the water when the session opens, rests on
//! its ice floe, and dives back in once the first message is sent.

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

use crate::ui::{Component, style};

/// Pixel map of a Baikal seal resting on an ice floe, facing left, without
/// its hind flippers.
///
/// Each entry is one terminal row holding an upper and a lower row of square
/// pixels. `.` is empty, `B` the body, `H` the muzzle, whiskers, and eye
/// catchlights, and `I` the ice. The eyes and nose are empty pixels.
///
/// The rows covered by [`TAIL_POSES`] stay empty from [`TAIL_COLUMN`] on, so
/// the current tail pose alone draws the hind flippers there.
///
/// Lit pixels sharing a cell share one tone, so the cell needs a foreground
/// color only. The right whiskers are the exception: they lie over the body,
/// so each of their cells pairs a highlight pixel with a body pixel. Only
/// color tells those two pixels apart, so the right whiskers merge into the
/// body when the terminal renders without colors.
const NERPA_PIXELS: [[&str; 2]; 7] = [
    [
        "................................",
        "......BBBBBBBB..................",
    ],
    [
        "....BBBBBBBBBBBB................",
        "...BBBBBBBBBBBBBB...............",
    ],
    [
        "..BBB.HBBBBB.HBBBBBBBB..........",
        "..BBB..BBBBB..BBBBBBBBBBB.......",
    ],
    [
        "..BBBHHHHHHHHBBBBBBBBBBBBB......",
        "..BBBHHH..HHHBBBBBBBBBBBBB......",
    ],
    [
        "HHHBHHHHHHHHHHBHHHBBBBBBBB......",
        "...BHHHHHHHHHHBBBBBBBBBBBB......",
    ],
    [
        "HHH.BBBBBBBBBBBHHHBBBBBBBB......",
        "....BBBBBBBBBBBBBBBBBBBBB.......",
    ],
    [
        "IIIIIIIIIIIIIIIIIIIIIIIIIIIIIIII",
        "...IIIIIII....IIIIIIII...IIIII..",
    ],
];

/// Width of the art in terminal columns.
const ART_WIDTH: usize = NERPA_PIXELS[0][0].len();

/// First art column drawn by [`TAIL_POSES`].
const TAIL_COLUMN: usize = 26;

/// Hind-flipper poses, in the [`NERPA_PIXELS`] pixel format, covering the
/// art columns from [`TAIL_COLUMN`] in its top rows.
///
/// Each line of a pose is one terminal row: its upper and then its lower
/// pixel row, separated by whitespace.
///
/// Like the seal on the documentation site, the poses turn the flippers
/// about the tail joint: at rest, tip slightly up, tip further up, and tip
/// slightly down.
const TAIL_POSES: [&str; 4] = [
    "
    ...... ......
    ...... ...BB.
    ..BBB. .BBB..
    BBB... BBB...
    BBBB.. B.BBB.
    ...BB. ......
    ",
    "
    ...... ......
    ...BB. ...BB.
    ..BB.. .BB...
    BBB... BBBB..
    BBBBB. B.BBB.
    ...... ......
    ",
    "
    ...... ...BB.
    ...BB. ..BB..
    ..BB.. .BB...
    BBBB.. BBBBB.
    BBBBB. B.....
    ...... ......
    ",
    "
    ...... ......
    ...... ......
    ..BBB. .BBBB.
    BBBB.. BBB...
    BBB... B.BB..
    ...BB. ...BB.
    ",
];

/// Index of the resting pose in [`TAIL_POSES`].
const TAIL_REST_POSE: usize = 0;

/// [`TAIL_POSES`] indices one wag plays in order, matching the seal on the
/// documentation site.
const TAIL_WAG: [usize; 10] = [1, 2, 1, 0, 3, 0, 1, 2, 1, 0];

/// Time each [`TAIL_WAG`] pose stays on screen.
const TAIL_STEP_MS: u128 = 120;

/// Full tail cycle: the art rests, then the hind flippers wag once.
const TAIL_PERIOD_MS: u128 = 6_000;

/// Portion of [`TAIL_PERIOD_MS`], from the cycle start, before the wag.
///
/// The wag fills the rest of the cycle, one [`TAIL_STEP_MS`] per
/// [`TAIL_WAG`] pose. Starting each cycle at rest keeps captures taken at
/// whole-period timestamps, such as pinned-clock feature recordings, on the
/// resting art.
const TAIL_REST_MS: u128 = 4_800;

/// Index of the [`TAIL_POSES`] entry, tip further up, held while the seal is
/// in the air.
const TAIL_AIRBORNE_POSE: usize = 2;

/// First pixel row of the ice floe, which is also the water surface.
///
/// Seal pixels at or below it are under water or behind the ice, so they are
/// never painted.
const WATERLINE_ROW: i32 = 12;

/// Columns of water painted left of the ice floe while the seal surfaces or
/// dives.
const WATER_WIDTH: i32 = 36;

/// Terminal rows above the art that the seal reaches at the top of a leap.
const HEADROOM_ROWS: i32 = 2;

/// Horizontal distance between ripple crests on the water.
const RIPPLE_SPACING: u8 = 6;

/// Time each ripple crest takes to drift one column away from the floe.
const RIPPLE_STEP_MS: u128 = 120;

/// Time the water ripples before the seal breaks the surface.
const SURFACE_RIPPLE_MS: u128 = 400;

/// Time each [`SURFACE_LEAP`] and [`DIVE_LEAP`] position stays on screen.
const LEAP_STEP_MS: u128 = 50;

/// Seal positions, one per [`LEAP_STEP_MS`], of the leap that carries it out
/// of the water left of the floe and onto its resting place.
///
/// Each entry holds the column offset, the pixel row offset, and the facing.
/// The seal jumps facing the floe and turns at the top of the leap, so it
/// lands facing the water. Row offsets stay even, so every terminal cell
/// keeps the pixel pairs the art was drawn with.
const SURFACE_LEAP: [(i32, i32, Facing); 14] = [
    (-34, 12, Facing::Right),
    (-32, 8, Facing::Right),
    (-29, 4, Facing::Right),
    (-26, 2, Facing::Right),
    (-23, 0, Facing::Right),
    (-20, -2, Facing::Right),
    (-17, -4, Facing::Right),
    (-14, -4, Facing::Left),
    (-11, -4, Facing::Left),
    (-8, -4, Facing::Left),
    (-5, -2, Facing::Left),
    (-3, -2, Facing::Left),
    (-1, 0, Facing::Left),
    (0, 0, Facing::Left),
];

/// Time after [`SURFACE_LEAP`] while the water calms and recedes under the
/// resting seal.
const SURFACE_SETTLE_MS: u128 = 300;

/// Time from opening the session until the seal rests on the floe.
const SURFACE_DURATION_MS: u128 =
    SURFACE_RIPPLE_MS + LEAP_STEP_MS * SURFACE_LEAP.len() as u128 + SURFACE_SETTLE_MS;

/// Column the splash centers on when the seal leaves the water.
const SURFACE_SPLASH_COLUMN: i32 = -10;

/// Time from opening the session until the seal breaks the surface and
/// splashes.
const SURFACE_SPLASH_START_MS: u128 = SURFACE_RIPPLE_MS + LEAP_STEP_MS;

/// Seal positions, one per [`LEAP_STEP_MS`], of the head-first dive from the
/// floe into the water, in the [`SURFACE_LEAP`] format.
const DIVE_LEAP: [(i32, i32, Facing); 12] = [
    (0, 0, Facing::Left),
    (-2, -2, Facing::Left),
    (-5, -2, Facing::Left),
    (-8, -4, Facing::Left),
    (-11, -4, Facing::Left),
    (-14, -4, Facing::Left),
    (-17, -2, Facing::Left),
    (-20, 0, Facing::Left),
    (-23, 2, Facing::Left),
    (-26, 6, Facing::Left),
    (-29, 8, Facing::Left),
    (-32, 12, Facing::Left),
];

/// Time after [`DIVE_LEAP`] while the water ripples over the seal, then
/// recedes.
const DIVE_SETTLE_MS: u128 = 400;

/// Time from the first message until the dive leaves no trace.
const DIVE_DURATION_MS: u128 = LEAP_STEP_MS * DIVE_LEAP.len() as u128 + DIVE_SETTLE_MS;

/// Column the splash centers on when the seal's head enters the water.
const DIVE_SPLASH_COLUMN: i32 = -18;

/// Time from the first message until the seal's head enters the water and
/// splashes.
const DIVE_SPLASH_START_MS: u128 = 8 * LEAP_STEP_MS;

/// Time the water takes to recede to the floe at the end of each scene.
const WATER_RECEDE_MS: u128 = 300;

/// Droplet frames of one splash, in the [`TAIL_POSES`] pixel format, played
/// one per [`SPLASH_STEP_MS`].
///
/// Each frame is centered on the splash column, and its last terminal row
/// sits right above the water. `H` marks a droplet.
const SPLASH_FRAMES: [&str; 3] = [
    "
    ........... ...........
    ........... .....H.....
    ....H.H.... ...H...H...
    ",
    "
    ........... ..H.....H..
    ....H.H.... ...........
    .H.......H. ...........
    ",
    "
    ........... ...........
    ..H.....H.. ...........
    H.........H ...........
    ",
];

/// Time each [`SPLASH_FRAMES`] entry stays on screen.
const SPLASH_STEP_MS: u128 = 90;

/// Glyph for a cell whose upper and lower pixels are both lit.
const FULL_BLOCK: char = '█';

/// Glyph for a cell whose upper pixel alone is lit.
const UPPER_HALF_BLOCK: char = '▀';

/// Glyph for a cell whose lower pixel alone is lit.
const LOWER_HALF_BLOCK: char = '▄';

/// Columns kept free between the art and the right edge of its area.
const RIGHT_PADDING: u16 = 1;

/// Pixel-art nerpa that greets a session before its first message.
///
/// Half-block glyphs give every terminal cell two square pixels, each filled
/// with a flat theme tone. The [`NerpaScene`] decides what the seal does: it
/// leaps out of the water onto its ice floe when the session opens, rests
/// there wagging its hind flippers every few seconds, and dives back into the
/// water after the first message. The frame derives only from the scene and
/// `unix_millis`, so equal inputs always paint identical frames.
///
/// A terminal without colors gets the same silhouette minus the right
/// whiskers, which only a second tone can draw over the body.
///
/// The resting art anchors to the bottom-right corner of the provided area;
/// the water and the leaps reach left of and above it, clipped to the area.
/// A surfacing or resting seal is skipped when the area is too small or
/// already holds any content, such as a saved-prompt notice, so it only
/// decorates an empty transcript. A diving seal only needs its resting place
/// blank, because the first message already fills the transcript top, and it
/// passes behind any transcript text in its way.
pub struct NerpaGreeting {
    color_support: style::ColorSupport,
    scene: NerpaScene,
    unix_millis: u128,
}

impl NerpaGreeting {
    /// Creates a colored greeting of the resting seal that paints the tail
    /// wag frame for `unix_millis`.
    pub fn new(unix_millis: u128) -> Self {
        Self {
            color_support: style::ColorSupport::Enabled,
            scene: NerpaScene::Resting,
            unix_millis,
        }
    }

    /// Sets what the seal does in this frame.
    #[must_use]
    pub fn scene(mut self, scene: NerpaScene) -> Self {
        self.scene = scene;

        self
    }

    /// Sets whether the terminal renders colors.
    ///
    /// Without colors a two-tone cell cannot show its second tone, so it is
    /// painted as one solid block instead.
    #[must_use]
    pub fn color_support(mut self, color_support: style::ColorSupport) -> Self {
        self.color_support = color_support;

        self
    }

    /// Returns whether the resting seal's tail wags at `unix_millis`.
    ///
    /// A resting seal only changes while its tail wags, so callers can redraw
    /// at frame rate during the wag and fall back to a slower cadence while
    /// the art rests.
    pub fn is_wagging(unix_millis: u128) -> bool {
        Self::wag_pose(unix_millis).is_some()
    }

    /// Renders the nerpa like [`Component::render`] and returns whether it
    /// painted the art.
    ///
    /// Callers use the result to skip frame-rate redraws while the art is
    /// hidden.
    pub fn render_visible(&self, frame: &mut Frame, area: Rect) -> bool {
        self.paint(frame.buffer_mut(), area)
    }

    /// Paints the nerpa into `buffer` when it fits inside `area` and the
    /// scene's required part of it is blank, returning whether it was
    /// painted.
    fn paint(&self, buffer: &mut Buffer, area: Rect) -> bool {
        self.try_paint(buffer, area).is_some()
    }

    /// Paints the nerpa like [`Self::paint`], returning `None` when it is
    /// skipped.
    ///
    /// Cells that already hold content are never painted over.
    fn try_paint(&self, buffer: &mut Buffer, area: Rect) -> Option<()> {
        let art_area = Self::art_area(area)?;
        let required_blank_area = match self.scene {
            NerpaScene::Diving { .. } => art_area,
            NerpaScene::Resting | NerpaScene::Surfacing { .. } => area,
        };
        Self::is_blank(buffer, required_blank_area).then_some(())?;

        let art_columns = i32::try_from(ART_WIDTH).ok()?;
        let art_rows = i32::try_from(NERPA_PIXELS.len()).ok()?;
        let stage = Stage::new(self.scene, self.unix_millis);
        for cell_row in -HEADROOM_ROWS..art_rows {
            for column in -WATER_WIDTH..art_columns {
                let Some(position) = Self::cell_position(area, art_area, column, cell_row) else {
                    continue;
                };
                let upper_tone = stage.pixel(column, cell_row * 2);
                let lower_tone = stage.pixel(column, cell_row * 2 + 1);
                let Some((glyph, foreground, background)) =
                    Self::cell_art(upper_tone, lower_tone, self.color_support)
                else {
                    continue;
                };

                let cell = &mut buffer[position];
                if cell.symbol() != " " {
                    continue;
                }
                cell.set_char(glyph).set_fg(foreground.color());
                if let Some(background) = background {
                    cell.set_bg(background.color());
                }
            }
        }

        Some(())
    }

    /// Returns the bottom-right rectangle occupied by the art, or `None` when
    /// it does not fit inside `area`.
    fn art_area(area: Rect) -> Option<Rect> {
        let width = u16::try_from(ART_WIDTH).ok()?;
        let height = u16::try_from(NERPA_PIXELS.len()).ok()?;
        let required_width = width.checked_add(RIGHT_PADDING)?;
        if area.width < required_width || area.height < height {
            return None;
        }

        Some(Rect::new(
            area.right() - required_width,
            area.bottom() - height,
            width,
            height,
        ))
    }

    /// Returns whether every cell in `area` is still an empty space.
    fn is_blank(buffer: &Buffer, area: Rect) -> bool {
        area.positions()
            .all(|position| buffer[position].symbol() == " ")
    }

    /// Returns the buffer position of the art cell at `column` and terminal
    /// `cell_row`, both relative to the top-left corner of `art_area`, or
    /// `None` when it falls outside `area`.
    fn cell_position(area: Rect, art_area: Rect, column: i32, cell_row: i32) -> Option<(u16, u16)> {
        let column_x = u16::try_from(i32::from(art_area.x) + column).ok()?;
        let row_y = u16::try_from(i32::from(art_area.y) + cell_row).ok()?;

        (column_x >= area.left() && row_y >= area.top()).then_some((column_x, row_y))
    }

    /// Returns the [`TAIL_POSES`] index shown at `unix_millis`, or `None`
    /// while the cycle rests.
    fn wag_pose(unix_millis: u128) -> Option<usize> {
        let wag_elapsed_ms = (unix_millis % TAIL_PERIOD_MS).checked_sub(TAIL_REST_MS)?;
        let wag_step = usize::try_from(wag_elapsed_ms / TAIL_STEP_MS).ok()?;

        TAIL_WAG.get(wag_step).copied()
    }

    /// Returns the glyph, foreground tone, and optional background tone of
    /// the cell made of `upper_tone` and `lower_tone`, or `None` when both
    /// pixels are empty.
    ///
    /// Only a cell whose two lit pixels differ in tone needs a background:
    /// its upper pixel is the foreground of an upper half block and its
    /// lower pixel shows through as the background. Without colors the
    /// background pixel would vanish, so the cell becomes a full block in the
    /// lower pixel's tone.
    fn cell_art(
        upper_tone: Option<Tone>,
        lower_tone: Option<Tone>,
        color_support: style::ColorSupport,
    ) -> Option<(char, Tone, Option<Tone>)> {
        match (upper_tone, lower_tone) {
            (None, None) => None,
            (Some(upper_tone), Some(lower_tone)) if upper_tone == lower_tone => {
                Some((FULL_BLOCK, upper_tone, None))
            }
            (Some(upper_tone), Some(lower_tone))
                if color_support == style::ColorSupport::Enabled =>
            {
                Some((UPPER_HALF_BLOCK, upper_tone, Some(lower_tone)))
            }
            (Some(_), Some(lower_tone)) => Some((FULL_BLOCK, lower_tone, None)),
            (Some(tone), None) => Some((UPPER_HALF_BLOCK, tone, None)),
            (None, Some(tone)) => Some((LOWER_HALF_BLOCK, tone, None)),
        }
    }
}

impl Component for NerpaGreeting {
    fn render(&self, frame: &mut Frame, area: Rect) {
        self.render_visible(frame, area);
    }
}

/// What the nerpa greeting does in one frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NerpaScene {
    /// The seal dives off the floe into the water after the first message.
    Diving {
        /// Time since the first message was sent.
        elapsed_ms: u128,
    },
    /// The seal rests on the floe and wags its hind flippers every few
    /// seconds.
    Resting,
    /// The seal leaps out of the water onto the floe after the session
    /// opens.
    Surfacing {
        /// Time since the session opened.
        elapsed_ms: u128,
    },
}

impl NerpaScene {
    /// Returns the scene `elapsed_ms` after the session opened: the seal
    /// surfaces, then rests.
    pub fn after_opening(elapsed_ms: u128) -> Self {
        if elapsed_ms < SURFACE_DURATION_MS {
            Self::Surfacing { elapsed_ms }
        } else {
            Self::Resting
        }
    }

    /// Returns the scene `elapsed_ms` after the first message, or `None` once
    /// the dive has left no trace.
    pub fn after_first_message(elapsed_ms: u128) -> Option<Self> {
        (elapsed_ms < DIVE_DURATION_MS).then_some(Self::Diving { elapsed_ms })
    }
}

/// Direction the seal's head points.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Facing {
    /// Toward the water, as the art is drawn.
    Left,
    /// Toward the floe, mirroring the art.
    Right,
}

/// Composition of one greeting frame: where the seal is, which tail pose it
/// holds, and what the water around the floe shows.
///
/// Positions are art columns and pixel rows relative to the top-left corner
/// of the resting art; the water and the leaps reach negative ones.
struct Stage {
    /// Ripple crest drift, in columns.
    ripple_phase: i32,
    /// Column offset, pixel row offset, and facing of the seal.
    seal: (i32, i32, Facing),
    /// Center column and [`SPLASH_FRAMES`] index of a visible splash.
    splash: Option<(i32, usize)>,
    /// [`TAIL_POSES`] index the seal holds.
    tail_pose: usize,
    /// Columns of water painted left of the floe.
    water_width: i32,
}

impl Stage {
    /// Composes the frame of `scene`, reading the tail wag of a resting seal
    /// from `unix_millis`.
    fn new(scene: NerpaScene, unix_millis: u128) -> Self {
        match scene {
            NerpaScene::Resting => Self {
                ripple_phase: 0,
                seal: (0, 0, Facing::Left),
                splash: None,
                tail_pose: NerpaGreeting::wag_pose(unix_millis).unwrap_or(TAIL_REST_POSE),
                water_width: 0,
            },
            NerpaScene::Surfacing { elapsed_ms } => Self::moving(
                Self::leap_position(&SURFACE_LEAP, elapsed_ms.saturating_sub(SURFACE_RIPPLE_MS)),
                elapsed_ms,
                SURFACE_DURATION_MS,
                (SURFACE_SPLASH_COLUMN, SURFACE_SPLASH_START_MS),
            ),
            NerpaScene::Diving { elapsed_ms } => Self::moving(
                Self::leap_position(&DIVE_LEAP, elapsed_ms),
                elapsed_ms,
                DIVE_DURATION_MS,
                (DIVE_SPLASH_COLUMN, DIVE_SPLASH_START_MS),
            ),
        }
    }

    /// Composes a frame `elapsed_ms` into a scene lasting `duration_ms`, with
    /// the seal at `seal` and a splash that starts at the given column and
    /// time.
    ///
    /// The seal raises its hind flippers while above its resting height, and
    /// the water recedes to the floe in the scene's final moments.
    fn moving(
        seal: (i32, i32, Facing),
        elapsed_ms: u128,
        duration_ms: u128,
        (splash_column, splash_start_ms): (i32, u128),
    ) -> Self {
        let splash_frame = elapsed_ms
            .checked_sub(splash_start_ms)
            .and_then(|splash_elapsed_ms| usize::try_from(splash_elapsed_ms / SPLASH_STEP_MS).ok())
            .filter(|frame| *frame < SPLASH_FRAMES.len());
        let remaining_ms = duration_ms.saturating_sub(elapsed_ms).min(WATER_RECEDE_MS);
        let water_width =
            u128::try_from(WATER_WIDTH).unwrap_or_default() * remaining_ms / WATER_RECEDE_MS;
        let ripple_phase = (elapsed_ms / RIPPLE_STEP_MS) % u128::from(RIPPLE_SPACING);

        Self {
            ripple_phase: i32::try_from(ripple_phase).unwrap_or_default(),
            seal,
            splash: splash_frame.map(|frame| (splash_column, frame)),
            tail_pose: if seal.1 < 0 {
                TAIL_AIRBORNE_POSE
            } else {
                TAIL_REST_POSE
            },
            water_width: i32::try_from(water_width).unwrap_or_default(),
        }
    }

    /// Returns the seal position `leap_elapsed_ms` into one leap, holding
    /// the last position once the leap ends.
    fn leap_position(leap: &[(i32, i32, Facing)], leap_elapsed_ms: u128) -> (i32, i32, Facing) {
        let step = usize::try_from(leap_elapsed_ms / LEAP_STEP_MS).unwrap_or(usize::MAX);

        leap.get(step)
            .or(leap.last())
            .copied()
            .unwrap_or((0, 0, Facing::Left))
    }

    /// Returns the tone of the pixel at `column` and pixel `row`, or `None`
    /// when it is empty.
    ///
    /// The seal covers the splash, and neither reaches the ice or the water.
    fn pixel(&self, column: i32, row: i32) -> Option<Tone> {
        self.seal_pixel(column, row)
            .or_else(|| self.splash_pixel(column, row))
            .or_else(|| Self::ice_pixel(column, row))
            .or_else(|| self.water_pixel(column, row))
    }

    /// Returns the seal's tone at `column` and pixel `row`, hiding the parts
    /// under the water or behind the ice.
    fn seal_pixel(&self, column: i32, row: i32) -> Option<Tone> {
        if row >= WATERLINE_ROW {
            return None;
        }

        let (seal_column, seal_row, facing) = self.seal;
        let offset_column = usize::try_from(column - seal_column).ok()?;
        let art_column = match facing {
            Facing::Left => offset_column,
            Facing::Right => (ART_WIDTH - 1).checked_sub(offset_column)?,
        };
        let art_row = usize::try_from(row - seal_row).ok()?;
        let terminal_row = art_row / 2;
        let is_lower = art_row % 2 == 1;
        let [upper_pixels, lower_pixels] =
            NERPA_PIXELS[..NERPA_PIXELS.len() - 1].get(terminal_row)?;
        let body_pixels = if is_lower { lower_pixels } else { upper_pixels };
        let tail_pixels = Self::tail_row(TAIL_POSES[self.tail_pose], terminal_row)
            .map(|(upper, lower)| if is_lower { lower } else { upper });

        Tone::from_pixel(Self::art_pixel(body_pixels, tail_pixels, art_column)?)
    }

    /// Returns the upper and lower pixel rows of terminal `row` in one
    /// [`TAIL_POSES`] entry, or `None` below the rows the pose covers.
    fn tail_row(tail_pose: &str, row: usize) -> Option<(&str, &str)> {
        let mut pixel_rows = tail_pose.split_whitespace().skip(row * 2);

        Some((pixel_rows.next()?, pixel_rows.next()?))
    }

    /// Returns the pixel at `column` of one art pixel row, read from
    /// `tail_pixels` for the columns the tail pose covers, or `None` right of
    /// the art.
    fn art_pixel(body_pixels: &str, tail_pixels: Option<&str>, column: usize) -> Option<u8> {
        match (tail_pixels, column.checked_sub(TAIL_COLUMN)) {
            (Some(tail_pixels), Some(tail_column)) => tail_pixels.as_bytes().get(tail_column),
            _ => body_pixels.as_bytes().get(column),
        }
        .copied()
    }

    /// Returns the droplet tone at `column` and pixel `row` while a splash
    /// shows.
    fn splash_pixel(&self, column: i32, row: i32) -> Option<Tone> {
        let (splash_column, frame) = self.splash?;
        let splash_pixels = SPLASH_FRAMES.get(frame)?;
        let splash_height = i32::try_from(splash_pixels.split_whitespace().count()).ok()?;
        let splash_row = usize::try_from(row - (WATERLINE_ROW - splash_height)).ok()?;
        let pixel_row = splash_pixels.split_whitespace().nth(splash_row)?;
        let half_width = i32::try_from(pixel_row.len() / 2).ok()?;
        let frame_column = usize::try_from(column - splash_column + half_width).ok()?;

        Tone::from_pixel(*pixel_row.as_bytes().get(frame_column)?)
    }

    /// Returns the ice tone at `column` and pixel `row` of the floe.
    fn ice_pixel(column: i32, row: i32) -> Option<Tone> {
        let column = usize::try_from(column).ok()?;
        let [upper_pixels, lower_pixels] = NERPA_PIXELS.last()?;
        let ice_pixels = match row - WATERLINE_ROW {
            0 => upper_pixels,
            1 => lower_pixels,
            _ => return None,
        };

        Tone::from_pixel(*ice_pixels.as_bytes().get(column)?)
    }

    /// Returns the water tone at `column` and pixel `row` left of the floe:
    /// a surface with ripple crests drifting away from the floe.
    fn water_pixel(&self, column: i32, row: i32) -> Option<Tone> {
        if column >= 0 || column < -self.water_width {
            return None;
        }

        match row - WATERLINE_ROW {
            0 => ((column + self.ripple_phase).rem_euclid(i32::from(RIPPLE_SPACING)) < 2)
                .then_some(Tone::Water),
            1 => Some(Tone::Water),
            _ => None,
        }
    }
}

/// Flat theme tone of one lit nerpa pixel.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Tone {
    /// Seal body.
    Body,
    /// Muzzle, whiskers, eye catchlights, and splash droplets.
    Highlight,
    /// Ice floe under the seal.
    Ice,
    /// Water the seal leaps out of and dives into.
    Water,
}

impl Tone {
    /// Parses one [`NERPA_PIXELS`], [`TAIL_POSES`], or [`SPLASH_FRAMES`]
    /// character, returning `None` for an empty pixel.
    fn from_pixel(pixel: u8) -> Option<Self> {
        match pixel {
            b'B' => Some(Self::Body),
            b'H' => Some(Self::Highlight),
            b'I' => Some(Self::Ice),
            _ => None,
        }
    }

    /// Maps the tone onto the active theme's semantic palette.
    fn color(self) -> Color {
        match self {
            Self::Body => style::palette::text_muted(),
            Self::Highlight => style::palette::text(),
            Self::Ice => style::palette::accent_soft(),
            Self::Water => style::palette::accent(),
        }
    }
}

#[cfg(test)]
#[path = "nerpa_greeting_test.rs"]
mod tests;
