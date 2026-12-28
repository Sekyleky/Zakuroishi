// Adapted from an MIT-licensed fork. The approach is Pocket Native's (github.com/whovian64/pocket-native, MIT, engine/gpu/src/lib.rs `skips`, `right_eye_off`).

use std::ops::Range;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Shown {
    Left,
    Right,
    Bottom,
}

const TOP: u8 = 1;
const BOTTOM: u8 = 2;
const TOP_LINES: f32 = 400.0;
const BOTTOM_LINES: f32 = 320.0;

const DRAWN: [u64; 11] = [
    0x0004_0000_0005_5F00,
    0x0004_0000_0007_6400,
    0x0004_0000_0007_6500,
    0x0004_0000_000D_0000,
    0x0004_0000_0005_7600,
    0x0004_0000_0005_A500,
    0x0004_0000_0008_4400,
    0x0004_0000_0017_FD00,
    0x0004_0000_001B_8700,
    0x0004_0000_001D_1900,
    0x0004_0000_001D_1A00,
];

pub(crate) fn always_drawn(program_id: u64) -> bool {
    DRAWN.contains(&program_id)
}

#[derive(Clone)]
struct LeftPicture {
    target: u32,
    output: Range<u32>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Rows {
    pub width: u32,
    pub gap: u32,
}

impl Rows {
    pub(crate) const WHOLE: Rows = Rows { width: 0, gap: 0 };

    pub(crate) fn new(width: u32, gap: u32) -> Rows {
        if width == 0 || gap == 0 { Rows::WHOLE } else { Rows { width, gap } }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct RightPicture {
    pub at: Range<u32>,
    pub rows: Rows,
    pub undrawn: bool,
    pub left_picture: Option<u32>,
}

#[derive(Clone)]
struct Copied {
    from: u32,
    to: u32,
    rows: Rows,
}

#[derive(Default, Clone)]
pub(crate) struct RightEye {
    pub(crate) follows_copies: bool,
    rehearsing: bool,
    given: Vec<(Shown, Range<u32>)>,
    drawing: bool,
    drawn: u8,
    target: u32,
    stereo: bool,
    left_eye: Option<LeftPicture>,
    left_targets: Vec<u32>,
    right_target: Option<u32>,
    left_behind: Vec<Range<u32>>,
    candidate: bool,
    seen: u32,
    short: u32,
    wrong: bool,
    skipping: bool,
    left_out: bool,
    undrawn: bool,
    uses_right_picture: bool,
    pictures: Vec<RightPicture>,
    last_left_output: Option<Range<u32>>,
    last_copy: Option<Copied>,
    unwatched: Vec<Range<u32>>,
}

impl RightEye {
    const LEARN: u32 = 4;
    const LONG: u32 = 60;
    const BREAKS: u32 = 3;
    const GIVEN: usize = 16;
    const TARGETS: usize = 8;
    const PICTURES: usize = 32;

    pub(crate) fn forget(&mut self) {
        *self = RightEye { follows_copies: self.follows_copies, ..RightEye::default() };
    }

    pub(crate) fn rehearsal(&self) -> RightEye {
        RightEye { rehearsing: true, ..self.clone() }
    }

    pub(crate) fn given(&mut self, top: bool, left: u32, right: u32, bytes: u32) {
        let mut give = |shown: Shown, start: u32| {
            if start == 0 {
                return;
            }
            self.given.retain(|(_, range)| range.start != start);
            self.given.push((shown, start..start.saturating_add(bytes)));
            if self.given.len() > Self::GIVEN {
                self.given.remove(0);
            }
        };
        if top {
            if self.left_eye.as_ref().is_some_and(|picture| overlap(&picture.output, &(left..left.saturating_add(bytes)))) {
                self.left_eye = None;
            }
            give(Shown::Left, left);
            if right != left {
                give(Shown::Right, right);
            }
        } else {
            give(Shown::Bottom, left);
        }
        if left != 0 && self.overlaps_kept_picture(&(left..left.saturating_add(bytes))) {
            self.off("a right eye's picture is shown to the left eye or on the bottom screen");
        }
    }

    pub(crate) fn skips_draw(&mut self, color: Range<u32>, depth: Option<Range<u32>>, lines: f32, unshown: bool) -> bool {
        let target = color.start;
        let sized = if lines == TOP_LINES {
            TOP
        } else if lines == BOTTOM_LINES {
            BOTTOM
        } else {
            0
        };
        if !self.drawing {
            self.drawing = true;
            self.left_out = false;
            self.uses_right_picture = false;
            self.drawn = sized;
            self.target = target;
            self.candidate = sized == TOP && self.stereo && !self.wrong && self.follows_a_left_picture_into(target);
            self.skipping = self.candidate && self.seen >= Self::LEARN;
            self.undrawn &= !self.candidate;
            if sized == TOP {
                self.left_eye = None;
            }
        } else if self.drawn | sized != self.drawn {
            if self.drawn == 0 && sized == TOP {
                self.target = target;
            }
            self.drawn |= sized;
            if self.drawn == TOP | BOTTOM {
                if self.candidate {
                    self.guessed_wrong(self.left_out, "a picture taken for the right eye's drew the bottom screen too");
                }
                self.skipping = false;
            }
        }
        for buffer in [Some(color), depth].into_iter().flatten() {
            if self.candidate && target == self.target {
                if !self.left_behind.contains(&buffer) {
                    self.left_behind.push(buffer);
                }
            } else if self.takes_right_picture(&buffer) {
                self.off("a right eye's picture is drawn over without a clear");
            } else if self.overlaps_kept_picture(&buffer) {
                self.off("a copy of a right eye's picture is drawn over");
            }
        }
        let skip = self.skipping && unshown && target == self.target;
        self.left_out |= skip;
        self.undrawn |= skip;
        skip
    }

    pub(crate) fn transferred(&mut self, input: Range<u32>, output: Range<u32>) -> bool {
        let of_right_picture = self.is_right_picture(&input);
        let of_undrawn_picture = self.is_undrawn(&input);
        let just_drawn = std::mem::take(&mut self.drawing);
        self.skipping = false;
        self.written(&output, Rows::WHOLE);
        let drawn_here = self.target == input.start;
        let shown = self.shown_on(&output);
        if !matches!(shown, Some(Shown::Left | Shown::Right)) {
            if of_right_picture {
                self.left_out = false;
                if shown == Some(Shown::Bottom) {
                    self.off("a right eye's picture was sent to the bottom screen");
                    self.hold_back_if_undrawn(output, of_undrawn_picture);
                } else {
                    self.keep_screen(output, of_undrawn_picture, "a right eye's picture was copied somewhere else than a screen");
                }
            }
            return false;
        }
        let guessed_right = just_drawn && drawn_here && self.candidate;
        if of_right_picture && !guessed_right {
            if shown == Some(Shown::Right) {
                self.keep_screen(output, of_undrawn_picture, "a right eye's picture was sent to a screen again");
                return false;
            }
            self.off("a right eye's picture was sent to the left eye");
        }
        let right = shown == Some(Shown::Right);
        let left_undrawn = drawn_here && std::mem::take(&mut self.left_out);
        if self.candidate && drawn_here {
            if !right {
                let shows_right_picture = left_undrawn || self.uses_right_picture;
                self.guessed_wrong(shows_right_picture, "a picture taken for the right eye's went to the left eye");
            } else if self.drawn == TOP {
                self.seen = self.seen.saturating_add(1);
                if self.seen == Self::LEARN {
                    self.tell(format_args!("its pictures are told apart from the left eye's, their draws are left out while it is not shown"));
                }
            }
        }
        if right {
            self.stereo = true;
            if drawn_here {
                self.right_target = Some(self.target);
            }
        } else if drawn_here {
            self.left_eye = Some(LeftPicture { target: self.target, output: output.clone() });
            self.last_left_output = Some(output.clone());
            if !self.left_targets.contains(&self.target) {
                if self.left_targets.len() == Self::TARGETS {
                    self.left_targets.remove(0);
                }
                self.left_targets.push(self.target);
            }
        }
        if right {
            self.watch_right_buffers(&output);
        }
        if right && (left_undrawn || of_undrawn_picture) {
            let left_picture = self.last_left_picture_like(&output);
            self.keep(RightPicture { at: output, rows: Rows::WHOLE, undrawn: true, left_picture });
        } else {
            self.hold_back_if_undrawn(output, left_undrawn || of_undrawn_picture);
        }
        left_undrawn
    }

    pub(crate) fn filled(&mut self, range: &Range<u32>) {
        self.written(range, Rows::WHOLE);
    }

    pub(crate) fn sampled_by_draw_into(&mut self, target: u32, texture: Range<u32>) {
        if !self.is_right_picture(&texture) {
            return;
        }
        let within_the_right_picture = self.drawing && self.candidate && target == self.target;
        if within_the_right_picture && (self.follows_copies || self.takes_right_picture(&texture)) {
            self.uses_right_picture = true;
            self.undrawn |= self.is_undrawn(&texture);
        } else {
            self.off("a draw samples a right eye's picture");
        }
    }

    pub(crate) fn copied(&mut self, from: &Range<u32>, to: &Range<u32>, rows: Rows) {
        let of_right_picture = self.is_right_picture(from);
        let undrawn = self.is_undrawn(from);
        self.written(to, rows);
        if !of_right_picture {
            self.last_copy = Some(Copied { from: from.start, to: to.start, rows });
        } else if matches!(self.shown_on(to), Some(Shown::Left | Shown::Bottom)) {
            self.off("a right eye's picture was copied to a screen");
            self.hold_back_if_undrawn(to.clone(), undrawn);
        } else if !self.follows_copies {
            self.off("a right eye's picture was copied");
        } else {
            let of_left_picture = self.last_copy.as_ref().filter(|copy| copy.from == from.start && copy.rows == rows && copy.to != to.start);
            let left_picture = of_left_picture.map(|copy| copy.to);
            self.keep(RightPicture { at: to.clone(), rows, undrawn, left_picture });
        }
    }

    pub(crate) fn read_by_cpu(&mut self, range: &Range<u32>, mapped: impl Fn(u32) -> u32) {
        let rights = self.given.iter().filter(|(shown, _)| *shown == Shown::Right).map(|(_, given)| given);
        if rights.chain(self.kept()).any(|held| overlap(&mapped_range(held, &mapped), range)) {
            self.off("the CPU reads a right eye's picture");
        }
    }

    pub(crate) fn touched_by_cpu(&mut self, range: &Range<u32>, mapped: impl Fn(u32) -> u32) {
        if self.kept().any(|held| overlap(&mapped_range(held, &mapped), range)) {
            self.off("the CPU or a DMA touches a right eye's picture");
        }
    }

    pub(crate) fn take_unwatched(&mut self) -> Vec<Range<u32>> {
        std::mem::take(&mut self.unwatched)
    }

    pub(crate) fn take_left_out_pictures(&mut self) -> Vec<RightPicture> {
        let replaceable = self.pictures.iter_mut().filter(|picture| picture.undrawn && picture.left_picture.is_some());
        replaceable
            .map(|picture| {
                picture.undrawn = false;
                picture.clone()
            })
            .collect()
    }

    pub(crate) fn is_off(&self) -> bool {
        self.wrong
    }

    fn kept(&self) -> impl Iterator<Item = &Range<u32>> {
        self.left_behind.iter().chain(self.pictures.iter().map(|picture| &picture.at))
    }

    fn is_right_picture(&self, range: &Range<u32>) -> bool {
        let shown_to_the_right_eye = self.given.iter().any(|(shown, given)| *shown == Shown::Right && overlap(given, range));
        shown_to_the_right_eye || self.kept().any(|held| overlap(held, range))
    }

    fn is_undrawn(&self, range: &Range<u32>) -> bool {
        let of_the_last_one_drawn = self.undrawn && self.takes_right_picture(range);
        of_the_last_one_drawn || self.pictures.iter().any(|picture| picture.undrawn && overlap(&picture.at, range))
    }

    fn overlaps_kept_picture(&self, range: &Range<u32>) -> bool {
        self.pictures.iter().any(|picture| overlap(&picture.at, range))
    }

    fn last_left_picture_like(&self, output: &Range<u32>) -> Option<u32> {
        let left = self.last_left_output.as_ref()?;
        (left.len() == output.len() && !overlap(left, output)).then_some(left.start)
    }

    fn keep_screen(&mut self, at: Range<u32>, undrawn: bool, use_when_not_followed: &str) {
        if !self.follows_copies {
            self.off(use_when_not_followed);
        }
        let left_picture = self.last_left_picture_like(&at);
        self.keep(RightPicture { at, rows: Rows::WHOLE, undrawn, left_picture });
    }

    fn hold_back_if_undrawn(&mut self, at: Range<u32>, undrawn: bool) {
        if undrawn {
            self.keep(RightPicture { at, rows: Rows::WHOLE, undrawn, left_picture: None });
        }
    }

    fn keep(&mut self, picture: RightPicture) {
        if picture.at.is_empty() {
            return;
        }
        if picture.undrawn && picture.left_picture.is_none() {
            self.off("a right eye's picture left out has no left one like it");
        }
        if self.pictures.len() == Self::PICTURES {
            self.off("a right eye's picture has too many copies");
            self.pictures.remove(0);
        }
        if !self.wrong {
            self.unwatched.push(picture.at.clone());
        }
        self.pictures.push(picture);
    }

    fn watch_right_buffers(&mut self, output: &Range<u32>) {
        if !self.wrong {
            self.unwatched.extend(self.left_behind.iter().chain([output]).cloned());
        }
    }

    fn takes_right_picture(&self, range: &Range<u32>) -> bool {
        self.left_behind.iter().any(|buffer| overlap(buffer, range))
    }

    fn follows_a_left_picture_into(&self, target: u32) -> bool {
        let shares_the_left_buffer = self.left_eye.as_ref().is_some_and(|picture| picture.target == target);
        let has_its_own_buffer = self.right_target == Some(target) && !self.left_targets.is_empty() && !self.left_targets.contains(&target);
        shares_the_left_buffer || has_its_own_buffer
    }

    fn written(&mut self, range: &Range<u32>, rows: Rows) {
        let covers = |held: &Range<u32>| range.start <= held.start && held.end <= range.end;
        if rows != Rows::WHOLE {
            self.pictures.retain(|picture| !(picture.rows == rows && picture.at == *range));
            return;
        }
        self.left_behind.retain(|buffer| !covers(buffer));
        for picture in std::mem::take(&mut self.pictures) {
            if covers(&picture.at) {
                continue;
            }
            if picture.rows != Rows::WHOLE || !overlap(&picture.at, range) {
                self.pictures.push(picture);
                continue;
            }
            for rest in [picture.at.start..range.start, range.end..picture.at.end] {
                if rest.start < rest.end {
                    let left_picture = picture.left_picture.map(|left| left + (rest.start - picture.at.start));
                    self.pictures.push(RightPicture { at: rest, left_picture, ..picture });
                }
            }
        }
    }

    pub(crate) fn holds_no_picture(&mut self, buffer: u32) -> bool {
        let found = self.pictures.iter().position(|picture| picture.undrawn && picture.at.contains(&buffer));
        found.map(|at| self.pictures.remove(at)).is_some()
    }

    pub(crate) fn pause(&mut self) {
        (self.seen, self.candidate, self.skipping) = (0, false, false);
    }

    fn off(&mut self, why: &str) {
        if !self.wrong {
            self.tell(format_args!("skipping off for this run, {why}"));
        }
        self.wrong = true;
        self.candidate = false;
        self.skipping = false;
    }

    fn shown_on(&self, output: &Range<u32>) -> Option<Shown> {
        let mut best: Option<(u32, Shown)> = None;
        for (shown, range) in &self.given {
            let overlap = range.end.min(output.end).saturating_sub(range.start.max(output.start));
            if overlap > 0 && best.is_none_or(|(most, _)| overlap >= most) {
                best = Some((overlap, *shown));
            }
        }
        best.map(|(_, shown)| shown)
    }

    fn tell(&self, news: std::fmt::Arguments) {
        if !self.rehearsing {
            log::info!("right eye: {news}");
        }
    }

    fn guessed_wrong(&mut self, left_out: bool, why: &str) {
        if left_out {
            self.off(why);
        } else {
            self.break_pattern(why);
        }
    }

    fn break_pattern(&mut self, why: &str) {
        self.candidate = false;
        if self.wrong {
            return;
        }
        if self.seen < Self::LONG {
            self.short += 1;
        }
        if self.short < Self::BREAKS {
            self.tell(format_args!("skipping paused after {} pictures, {why}", self.seen));
            self.seen = 0;
        } else {
            self.off(why);
        }
    }
}

fn mapped_range(range: &Range<u32>, mapped: impl Fn(u32) -> u32) -> Range<u32> {
    let start = mapped(range.start);
    start..start.saturating_add(range.end - range.start)
}

fn overlap(a: &Range<u32>, b: &Range<u32>) -> bool {
    a.start < b.end && b.start < a.end
}

#[cfg(test)]
mod tests {
    use super::{Copied, RightEye, Rows, BOTTOM_LINES, TOP_LINES};
    use std::ops::Range;

    const DRAWN: u32 = 0x1800_0000;
    const LEFT: u32 = 0x2000_0000;
    const RIGHT: u32 = 0x2010_0000;
    const BOTTOM: u32 = 0x2020_0000;
    const SIZE: u32 = 0x3_2000;

    fn buffer(start: u32) -> Range<u32> {
        start..start + SIZE
    }

    fn output(start: u32) -> Range<u32> {
        start - 0x2000..start - 0x2000 + SIZE
    }

    fn eye() -> RightEye {
        let mut eye = RightEye::default();
        eye.given(true, LEFT, RIGHT, SIZE);
        eye.given(false, BOTTOM, 0, SIZE);
        eye
    }

    fn picture(eye: &mut RightEye, draws: u32, lines: f32, to: u32, unshown: bool) -> u32 {
        eye.filled(&buffer(DRAWN));
        let skipped = (0..draws).filter(|_| eye.skips_draw(buffer(DRAWN), None, lines, unshown)).count() as u32;
        assert_eq!(eye.transferred(buffer(DRAWN), output(to)), skipped > 0);
        skipped
    }

    fn frame(eye: &mut RightEye, unshown: bool) -> u32 {
        picture(eye, 10, TOP_LINES, LEFT, unshown);
        let right = picture(eye, 10, TOP_LINES, RIGHT, unshown);
        picture(eye, 3, BOTTOM_LINES, BOTTOM, unshown);
        right
    }

    #[test]
    fn the_right_eyes_draws_are_left_out_once_learnt_and_never_the_left_eyes() {
        let mut eye = eye();
        let skipped: Vec<u32> = (0..8).map(|_| frame(&mut eye, true)).collect();
        assert_eq!(skipped, [0, 0, 0, 0, 0, 10, 10, 10]);
    }

    #[test]
    fn nothing_is_left_out_while_the_right_eye_is_shown() {
        let mut eye = eye();
        assert!((0..8).all(|_| frame(&mut eye, false) == 0));
        assert_eq!(frame(&mut eye, true), 10);
    }

    #[test]
    fn a_pass_into_another_buffer_is_drawn() {
        let mut eye = eye();
        (0..8).for_each(|_| _ = frame(&mut eye, true));
        picture(&mut eye, 10, TOP_LINES, LEFT, true);
        assert!(eye.skips_draw(buffer(DRAWN), None, TOP_LINES, true));
        assert!(!eye.skips_draw(buffer(0x1900_0000), None, 256.0, true));
    }

    #[test]
    fn a_game_that_sends_the_left_picture_again_is_untouched() {
        let mut eye = eye();
        for _ in 0..8 {
            assert_eq!(picture(&mut eye, 10, TOP_LINES, LEFT, true), 0);
            assert!(!eye.transferred(buffer(DRAWN), output(RIGHT)));
        }
    }

    #[test]
    fn a_game_without_a_right_eye_buffer_is_untouched() {
        let mut eye = RightEye::default();
        eye.given(true, LEFT, LEFT, SIZE);
        for _ in 0..8 {
            assert_eq!(picture(&mut eye, 10, TOP_LINES, LEFT, true), 0);
            assert_eq!(picture(&mut eye, 10, TOP_LINES, LEFT, true), 0);
        }
    }

    fn learnt() -> RightEye {
        let mut eye = eye();
        (0..8).for_each(|_| _ = frame(&mut eye, true));
        eye
    }

    fn following() -> RightEye {
        RightEye { follows_copies: true, ..eye() }
    }

    fn learnt_following() -> RightEye {
        RightEye { follows_copies: true, ..learnt() }
    }

    fn turned_off(mut eye: RightEye) -> bool {
        eye.is_off() && (0..70).all(|_| frame(&mut eye, true) == 0)
    }

    #[test]
    fn any_read_of_a_right_eyes_buffer_turns_it_off() {
        let inside = |start: u32| start + 0x100..start + 0x200;
        let reads: [(&str, fn(&mut RightEye, Range<u32>)); 4] = [
            ("a texture", |eye, range| eye.sampled_by_draw_into(0x1900_0000, range)),
            ("a copy", |eye, range| eye.copied(&range, &(0x2900_0000..0x2900_1000), Rows::WHOLE)),
            ("a transfer", |eye, range| _ = eye.transferred(range, 0x2900_0000..0x2900_1000)),
            ("the CPU", |eye, range| eye.read_by_cpu(&range, |paddr| paddr)),
        ];
        for (reader, read) in reads {
            let mut eye = learnt();
            read(&mut eye, inside(LEFT));
            read(&mut eye, inside(DRAWN));
            assert!(!eye.is_off(), "{reader} reads the left eye's");
            assert_eq!(frame(&mut eye, true), 10);
            read(&mut eye, inside(RIGHT));
            assert!(turned_off(eye), "{reader}");
        }
    }

    #[test]
    fn any_read_of_the_buffer_the_right_eye_was_drawn_into_turns_it_off() {
        let reads: [(&str, fn(&mut RightEye)); 6] = [
            ("a texture", |eye| eye.sampled_by_draw_into(0x1900_0000, buffer(DRAWN))),
            ("a texture of the next picture", |eye| eye.sampled_by_draw_into(DRAWN, buffer(DRAWN))),
            ("a copy", |eye| eye.copied(&buffer(DRAWN), &(0x2900_0000..0x2900_1000), Rows::WHOLE)),
            ("a transfer", |eye| _ = eye.transferred(buffer(DRAWN), 0x2900_0000..0x2900_1000)),
            ("a transfer to a screen", |eye| _ = eye.transferred(buffer(DRAWN), output(LEFT))),
            ("the CPU", |eye| eye.read_by_cpu(&buffer(DRAWN), |paddr| paddr)),
        ];
        for (reader, read) in reads {
            for pictures in [1, 8] {
                let mut eye = eye();
                for _ in 0..pictures {
                    frame(&mut eye, true);
                    picture(&mut eye, 10, TOP_LINES, LEFT, true);
                    picture(&mut eye, 10, TOP_LINES, RIGHT, true);
                }
                assert!(!eye.is_off());
                read(&mut eye);
                assert!(eye.is_off(), "{reader} after {pictures} pictures");
            }
        }
    }

    #[test]
    fn a_skipped_picture_copied_off_screen_turns_it_off() {
        let mut eye = eye();
        (0..8).for_each(|_| _ = frame(&mut eye, true));
        picture(&mut eye, 10, TOP_LINES, LEFT, true);
        assert!(eye.skips_draw(buffer(DRAWN), None, TOP_LINES, true));
        eye.transferred(buffer(DRAWN), 0x2900_0000..0x2900_1000);
        assert!((0..70).all(|_| frame(&mut eye, true) == 0));
    }

    const COPY: u32 = 0x2900_0000;
    const LEFT_COPY: u32 = 0x2A00_0000;
    const ROWS: Rows = Rows { width: 0x1000, gap: 0x200 };

    #[test]
    fn a_game_that_uses_a_right_picture_elsewhere_turns_it_off() {
        let uses: [(&str, fn(&mut RightEye, Range<u32>)); 7] = [
            ("a texture", |eye, range| eye.sampled_by_draw_into(0x1900_0000, range)),
            ("a texture of the next picture", |eye, range| eye.sampled_by_draw_into(DRAWN, range)),
            ("a copy to the bottom screen", |eye, range| eye.copied(&range, &output(BOTTOM), Rows::WHOLE)),
            ("a copy to the left eye", |eye, range| eye.copied(&range, &output(LEFT), Rows::WHOLE)),
            ("a transfer to the bottom screen", |eye, range| _ = eye.transferred(range, output(BOTTOM))),
            ("a transfer to the left eye", |eye, range| _ = eye.transferred(range, output(LEFT))),
            ("the CPU", |eye, range| eye.read_by_cpu(&range, |paddr| paddr)),
        ];
        for (reader, read) in uses {
            for pictures in [1, 8] {
                for held in [RIGHT, DRAWN, COPY] {
                    let mut eye = following();
                    for _ in 0..pictures {
                        frame(&mut eye, true);
                    }
                    for (to, copy) in [(LEFT, LEFT_COPY), (RIGHT, COPY)] {
                        picture(&mut eye, 10, TOP_LINES, to, true);
                        eye.copied(&buffer(DRAWN), &buffer(copy), ROWS);
                    }
                    assert!(!eye.is_off());
                    read(&mut eye, held + 0x100..held + 0x200);
                    assert!(eye.is_off(), "{reader} of 0x{held:X} after {pictures} pictures");
                }
            }
        }
    }

    #[test]
    fn a_copy_of_a_copy_is_followed_until_a_picture_is_left_out() {
        for (pictures, left_out) in [(3, false), (8, true)] {
            let mut eye = following();
            (0..pictures).for_each(|_| _ = frame_with_copies(&mut eye));
            eye.copied(&buffer(COPY), &buffer(COPY + 0x10_0000), Rows::WHOLE);
            assert_eq!(eye.is_off(), left_out);
            eye.sampled_by_draw_into(0x1900_0000, buffer(COPY + 0x10_0000));
            assert!(eye.is_off());
        }
    }

    fn frame_with_copies(eye: &mut RightEye) -> u32 {
        let mut skipped = 0;
        for (lines, to, copy) in [(TOP_LINES, LEFT, LEFT_COPY), (TOP_LINES, RIGHT, COPY)] {
            eye.filled(&buffer(DRAWN));
            for _ in 0..10 {
                skipped += eye.skips_draw(buffer(DRAWN), None, lines, true) as u32;
                eye.sampled_by_draw_into(DRAWN, buffer(copy));
            }
            eye.copied(&buffer(DRAWN), &buffer(copy), ROWS);
            eye.transferred(buffer(DRAWN), output(to));
        }
        skipped
    }

    #[test]
    fn a_copy_only_the_right_eye_uses_is_followed() {
        let mut eye = learnt_following();
        assert!((0..70).all(|_| frame_with_copies(&mut eye) == 10));
        assert!(!eye.is_off());
        let replaced: Vec<_> = eye.take_left_out_pictures().into_iter().map(|picture| (picture.at, picture.rows, picture.left_picture)).collect();
        assert_eq!(
            replaced,
            [(buffer(COPY), ROWS, Some(LEFT_COPY)), (output(RIGHT), Rows::WHOLE, Some(output(LEFT).start))]
        );
        assert!(eye.take_left_out_pictures().is_empty());
        eye.sampled_by_draw_into(0x1900_0000, buffer(COPY));
        assert!(eye.is_off(), "still the right eye's");
    }

    #[test]
    fn memory_written_over_is_no_copy_any_more() {
        let half = COPY + SIZE / 2;
        let writes: [(&str, fn(&mut RightEye), [bool; 2]); 4] = [
            ("a fill", |eye| eye.filled(&buffer(COPY)), [false, false]),
            ("a fill of its first half", |eye| eye.filled(&(COPY..COPY + SIZE / 2)), [false, true]),
            ("a copy with the same gaps", |eye| eye.copied(&buffer(LEFT_COPY), &buffer(COPY), ROWS), [true, true]),
            ("a copy", |eye| eye.copied(&buffer(LEFT_COPY), &buffer(COPY), Rows::WHOLE), [false, false]),
        ];
        for (name, write, kept) in writes {
            for (part, kept) in [COPY..half, half..COPY + SIZE].into_iter().zip(kept) {
                let mut eye = learnt_following();
                for (to, copy) in [(LEFT, LEFT_COPY), (RIGHT, COPY)] {
                    picture(&mut eye, 10, TOP_LINES, to, true);
                    eye.copied(&buffer(DRAWN), &buffer(copy), Rows::WHOLE);
                }
                write(&mut eye);
                eye.sampled_by_draw_into(0x1900_0000, part.clone());
                assert_eq!(eye.is_off(), kept, "{name}, {part:X?}");
            }
        }
    }

    #[test]
    fn a_copy_of_nothing_is_not_kept() {
        let mut eye = learnt_following();
        frame_with_copies(&mut eye);
        let nothing = |start: u32| start..start;
        eye.copied(&nothing(LEFT_COPY + 0x100), &nothing(0x2B00_0000), Rows::WHOLE);
        eye.last_copy = eye.last_copy.take().map(|copy| Copied { from: COPY + 0x100, ..copy });
        eye.copied(&nothing(COPY + 0x100), &nothing(0x2C00_0000), Rows::WHOLE);
        assert!(!eye.is_off());
        assert!(eye.take_left_out_pictures().iter().all(|picture| !picture.at.is_empty()));
    }

    #[test]
    fn a_right_picture_in_a_buffer_not_yet_shown_waits_for_its_eye() {
        const NEW: [u32; 2] = [0x2300_0000, 0x2310_0000];
        for (shown_right, off) in [(true, false), (false, true)] {
            let mut eye = learnt_following();
            picture(&mut eye, 10, TOP_LINES, LEFT, true);
            assert!(eye.skips_draw(buffer(DRAWN), None, TOP_LINES, true));
            eye.transferred(buffer(DRAWN), buffer(NEW[1]));
            assert!(!eye.is_off());
            let [left, right] = if shown_right { NEW } else { [NEW[1], NEW[0]] };
            eye.given(true, left, right, SIZE);
            assert_eq!(eye.is_off(), off);
            assert_eq!(eye.holds_no_picture(left), off);
        }
    }

    #[test]
    fn the_right_eyes_own_draws_may_sample_its_picture() {
        let mut eye = learnt();
        picture(&mut eye, 10, TOP_LINES, LEFT, true);
        assert!(eye.skips_draw(buffer(DRAWN), None, TOP_LINES, true));
        eye.sampled_by_draw_into(DRAWN, buffer(DRAWN));
        assert!(eye.skips_draw(buffer(DRAWN), None, TOP_LINES, true));
        assert!(!eye.is_off());
    }

    #[test]
    fn touching_a_picture_left_undrawn_turns_it_off_and_other_writes_do_not() {
        let mut eye = eye();
        frame(&mut eye, true);
        eye.touched_by_cpu(&buffer(RIGHT), |paddr| paddr);
        assert!(!eye.is_off(), "nothing is left undrawn yet");
        frame(&mut eye, true);
        (0..8).for_each(|_| _ = frame(&mut eye, true));
        eye.touched_by_cpu(&buffer(LEFT), |paddr| paddr);
        assert!(!eye.is_off());
        eye.touched_by_cpu(&buffer(RIGHT), |paddr| paddr);
        assert!(turned_off(eye));
    }

    #[test]
    fn a_right_eye_with_a_buffer_of_its_own_is_left_out_too() {
        const OWN: u32 = 0x1810_0000;
        let mut eye = eye();
        let skipped: Vec<u32> = (0..8)
            .map(|_| {
                picture(&mut eye, 10, TOP_LINES, LEFT, true);
                let skipped = (0..10).filter(|_| eye.skips_draw(buffer(OWN), None, TOP_LINES, true)).count() as u32;
                assert_eq!(eye.transferred(buffer(OWN), output(RIGHT)), skipped > 0);
                skipped
            })
            .collect();
        assert_eq!(skipped, [0, 0, 0, 0, 0, 10, 10, 10]);
    }

    #[test]
    fn a_left_picture_already_shown_is_not_followed_by_its_right_one() {
        let mut eye = learnt();
        for _ in 0..5 {
            assert_eq!(picture(&mut eye, 10, TOP_LINES, LEFT, true), 0);
            eye.given(true, LEFT, LEFT, SIZE);
        }
        assert!(!eye.is_off());
        eye.given(true, LEFT, RIGHT, SIZE);
        assert_eq!(frame(&mut eye, true), 10);
    }

    #[test]
    fn a_capture_has_the_pattern_learnt_anew() {
        let mut eye = eye();
        (0..8).for_each(|_| _ = frame(&mut eye, true));
        eye.pause();
        let skipped: Vec<u32> = (0..6).map(|_| frame(&mut eye, true)).collect();
        assert_eq!(skipped, [0, 0, 0, 0, 10, 10]);
    }

    #[test]
    fn a_right_eyes_picture_not_cleared_before_the_next_one_turns_it_off() {
        const DEPTH: u32 = 0x1840_0000;
        let play = |cleared: &[u32]| {
            let mut eye = eye();
            for _ in 0..8 {
                for (lines, to) in [(TOP_LINES, LEFT), (TOP_LINES, RIGHT), (BOTTOM_LINES, BOTTOM)] {
                    cleared.iter().for_each(|&start| eye.filled(&buffer(start)));
                    eye.skips_draw(buffer(DRAWN), Some(buffer(DEPTH)), lines, true);
                    eye.transferred(buffer(DRAWN), output(to));
                }
            }
            eye.is_off()
        };
        assert!(!play(&[DRAWN, DEPTH]));
        assert!(play(&[DRAWN]), "the next picture is tested against its depth");
        assert!(play(&[DEPTH]), "the next picture is drawn over it");
        assert!(play(&[]));
    }

    #[test]
    fn a_wrong_guess_turns_it_off_and_its_picture_is_never_shown() {
        let mut eye = learnt();
        picture(&mut eye, 10, TOP_LINES, LEFT, true);
        assert_eq!(picture(&mut eye, 10, TOP_LINES, LEFT, true), 10);
        assert!(eye.holds_no_picture(LEFT));
        assert!(!eye.holds_no_picture(LEFT));
        assert!(turned_off(eye));

        for sent_to in [LEFT, BOTTOM] {
            let mut eye = learnt_following();
            (0..2).for_each(|_| _ = frame_with_copies(&mut eye));
            eye.pause();
            picture(&mut eye, 10, TOP_LINES, LEFT, true);
            assert!(!eye.skips_draw(buffer(DRAWN), None, TOP_LINES, true));
            eye.sampled_by_draw_into(DRAWN, buffer(COPY));
            eye.transferred(buffer(DRAWN), output(sent_to));
            assert!(eye.is_off());
            assert!(eye.holds_no_picture(sent_to), "0x{sent_to:X}");
        }
    }

    #[test]
    fn misses_that_left_nothing_out_pause_it_and_turn_it_off_when_soon_after_each_other() {
        let miss_after = |eye: &mut RightEye, pictures: u32| {
            (0..pictures).for_each(|_| _ = frame(eye, false));
            picture(eye, 10, TOP_LINES, LEFT, false);
            picture(eye, 10, TOP_LINES, LEFT, false);
        };
        let mut paused = eye();
        miss_after(&mut paused, 8);
        assert!(!paused.is_off());
        let skipped: Vec<u32> = (0..6).map(|_| frame(&mut paused, true)).collect();
        assert_eq!(skipped, [0, 0, 0, 0, 10, 10]);

        let mut short = eye();
        (0..3).for_each(|_| miss_after(&mut short, RightEye::LEARN + 1));
        assert!(turned_off(short));

        let mut long = eye();
        (0..3).for_each(|_| miss_after(&mut long, RightEye::LONG + 5));
        assert!(!long.is_off());
    }

    #[test]
    fn a_right_eye_picture_that_draws_the_bottom_screen_too_is_drawn_from_there() {
        let mut eye = eye();
        (0..8).for_each(|_| _ = frame(&mut eye, true));
        picture(&mut eye, 10, TOP_LINES, LEFT, true);
        let skipped_top = (0..10).filter(|_| eye.skips_draw(buffer(DRAWN), None, TOP_LINES, true)).count();
        let skipped_bottom = (0..3).filter(|_| eye.skips_draw(buffer(DRAWN), None, BOTTOM_LINES, true)).count();
        assert_eq!((skipped_top, skipped_bottom), (10, 0));
        assert!(!eye.transferred(buffer(0x1810_0000), output(BOTTOM)));
        assert!(eye.transferred(buffer(DRAWN), output(LEFT)));
    }

    #[test]
    fn a_right_eye_picture_that_starts_with_another_pass_is_drawn() {
        let mut eye = eye();
        let mut pass_then = |eye: &mut RightEye, to: u32| {
            let pass = eye.skips_draw(buffer(0x1900_0000), None, 256.0, true);
            picture(eye, 10, TOP_LINES, to, true) + pass as u32
        };
        let skipped: Vec<u32> = (0..8).map(|_| pass_then(&mut eye, LEFT) + pass_then(&mut eye, RIGHT)).collect();
        assert!(skipped.iter().all(|&count| count == 0));
    }
}
