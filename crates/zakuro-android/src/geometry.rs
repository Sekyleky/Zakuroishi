use crate::settings::{Advanced, Filter, InsetCorner, Layout, PictureEffect, ScreenRotation, StereoMode};
use zakuro_gpu::backend::ScreenOrientation;
use zakuro_gpu::{ScreenFilter, ScreenLayout, Shown, Stereo, Viewport};

pub fn display(settings: &Advanced, external: bool, connected: bool) -> Advanced {
    let mut result = settings.clone();
    if settings.dual_display && connected {
        result.layout = if external {
            Layout::BottomOnly
        } else {
            Layout::TopOnly
        };
        if external {
            result.stretch = settings.external_stretch;
        }
        if external != settings.swap_screens {
            result.stereo = StereoMode::Off;
        }
    }
    result
}

/// the main window while the on-screen console shows: both screens in its cut-outs, whatever layout,
/// rotation or stretch is set. 3D that splits the window has no room there and shows flat.
pub fn console(mut settings: Advanced, places: Option<[[f32; 3]; 2]>) -> Advanced {
    if places.is_some() {
        settings.console = places;
        settings.layout = Layout::Custom;
        settings.screen_rotation = ScreenRotation::Normal;
        settings.stretch = false;
        if matches!(settings.stereo, StereoMode::SideBySide | StereoMode::HalfSideBySide) {
            settings.stereo = StereoMode::Off;
        }
    }
    settings
}

/// the screens with EnlargeScreen on: the small one big and the big one small,
/// or in a one-screen layout the other screen. stacked and side by side go to
/// the big-and-small layout with the bottom screen big. with the on-screen
/// console it is Swap screens, the cut-outs trading pictures; the player's own
/// custom layout stays as placed.
pub fn enlarged(settings: &Advanced, on: bool) -> Advanced {
    let mut result = settings.clone();
    if on {
        if settings.layout == Layout::Custom && settings.console.is_none() {
            return result;
        }
        // no small screen to swap with: the other one goes big
        if matches!(settings.layout, Layout::Stacked | Layout::SideBySide) {
            result.layout = Layout::LargeTop;
        }
        result.swap_screens = !result.swap_screens;
    }
    result
}

pub fn layout(settings: &Advanced) -> ScreenLayout {
    match settings.layout {
        Layout::Stacked => ScreenLayout::Stacked,
        Layout::SideBySide => ScreenLayout::SideBySide,
        Layout::TopOnly => ScreenLayout::TopOnly,
        Layout::BottomOnly => ScreenLayout::BottomOnly,
        Layout::LargeTop => ScreenLayout::LargeTop,
        Layout::Hybrid => ScreenLayout::Hybrid,
        Layout::Custom => ScreenLayout::Custom,
        Layout::Inset => ScreenLayout::Inset,
    }
}
pub fn spacing(settings: &Advanced) -> zakuro_gpu::backend::ScreenSpacing {
    zakuro_gpu::backend::ScreenSpacing {
        gap: settings.screen_gap as f32,
        small: settings.small_screen as f32 / 100.0,
        custom: settings.console.unwrap_or([[settings.top_x, settings.top_y, settings.top_size], [settings.bottom_x, settings.bottom_y, settings.bottom_size]].map(|place| place.map(|percent| percent as f32 / 100.0))),
        inset: zakuro_gpu::backend::Inset {
            left: matches!(settings.inset_corner, InsetCorner::TopLeft | InsetCorner::BottomLeft),
            lower: matches!(settings.inset_corner, InsetCorner::BottomLeft | InsetCorner::BottomRight),
            size: settings.inset_size as f32 / 100.0,
            opacity: settings.inset_opacity as f32 / 100.0,
            ..Default::default()
        },
    }
}
pub fn filter(settings: &Advanced) -> ScreenFilter {
    match settings.filter {
        Filter::Smooth => ScreenFilter::Smooth,
        Filter::Sharp => ScreenFilter::Sharp,
        Filter::Pixels => ScreenFilter::Pixels,
    }
}
pub fn effect(settings: &Advanced) -> (zakuro_gpu::PictureEffect, f32) {
    use zakuro_gpu::PictureEffect as Effect;
    let effect = match settings.picture_effect {
        PictureEffect::None => Effect::None,
        PictureEffect::Sharpen => Effect::Sharpen,
        PictureEffect::VividColours => Effect::Vivid,
        PictureEffect::Scanlines => Effect::Scanlines,
        PictureEffect::SmoothEdges => Effect::Smooth,
        PictureEffect::Upscale => Effect::Upscale,
        PictureEffect::Custom => Effect::Custom,
    };
    (effect, settings.effect_strength as f32 / 100.0)
}
/// the colour around the screens as RGB, 0 to 1.
pub fn background(settings: &Advanced) -> [f32; 3] {
    settings.background_rgb().map(|c| c as f32 / 255.0)
}
pub fn stereo(settings: &Advanced) -> Stereo {
    use zakuro_gpu::StereoMode as Mode;
    Stereo {
        swap: settings.stereo_swap,
        mode: match settings.stereo {
            StereoMode::Off => Mode::Off,
            StereoMode::Anaglyph => Mode::Anaglyph,
            StereoMode::SideBySide => Mode::SideBySide,
            StereoMode::HalfSideBySide => Mode::HalfSideBySide,
            StereoMode::Interlaced => Mode::Interlaced,
        },
    }
}
pub fn places(settings: &Advanced, width: u32, height: u32, right: bool) -> Vec<(Viewport, Shown)> {
    zakuro_gpu::backend::place_configured(
        width,
        height,
        layout(settings),
        // the Activity's orientation setting turns the window; this turns the screens inside it
        orientation(settings),
        settings.top_width,
        settings.integer_scale,
        stereo(settings),
        right,
        settings.stretch,
        settings.swap_screens,
        spacing(settings),
    )
}
pub fn orientation(settings: &Advanced) -> ScreenOrientation {
    match settings.screen_rotation {
        ScreenRotation::Normal => ScreenOrientation::North,
        ScreenRotation::Clockwise => ScreenOrientation::East,
        ScreenRotation::UpsideDown => ScreenOrientation::South,
        ScreenRotation::Counterclockwise => ScreenOrientation::West,
    }
}
pub fn touch(settings: &Advanced, width: u32, height: u32, x: f32, y: f32) -> Option<(u16, u16)> {
    let orientation = orientation(settings);
    let mut drawn = places(settings, width, height, true);
    // the inset lies over the big screen: what is drawn on top takes the touch
    if settings.layout == Layout::Inset {
        drawn.reverse();
        drawn.retain(|(v, _)| x >= v.x && x < v.x + v.width && y >= v.y && y < v.y + v.height);
        drawn.truncate(1);
    }
    drawn
        .into_iter()
        .find_map(|(v, shown)| {
            (shown == Shown::Bottom)
                .then(|| {
                    if orientation == ScreenOrientation::North {
                        return crate::transform::touch(x, y, [v.x, v.y, v.width, v.height]);
                    }
                    // the window point as a share of the turned screen, turned back to the console's
                    let (u, w) = ((x - v.x) / v.width, (y - v.y) / v.height);
                    if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&w) {
                        return None;
                    }
                    let (u, w) = turn(orientation, u, w);
                    Some((((u * 320.0) as u16).min(319), ((w * 240.0) as u16).min(239)))
                })
                .flatten()
        })
}
/// a share of the turned screen, window-side, as a share of the console's screen.
fn turn(orientation: ScreenOrientation, u: f32, w: f32) -> (f32, f32) {
    match orientation {
        ScreenOrientation::North => (u, w),
        ScreenOrientation::East => (w, 1.0 - u),
        ScreenOrientation::South => (1.0 - u, 1.0 - w),
        ScreenOrientation::West => (1.0 - w, u),
    }
}
/// where a console point of the bottom screen shows in the window, inside its viewport v.
pub fn point(settings: &Advanced, v: Viewport, [x, y]: [f32; 2]) -> (f32, f32) {
    let (u, w) = (x / 320.0, y / 240.0);
    let (u, w) = match orientation(settings) {
        ScreenOrientation::North => (u, w),
        ScreenOrientation::East => (1.0 - w, u),
        ScreenOrientation::South => (1.0 - u, 1.0 - w),
        ScreenOrientation::West => (w, 1.0 - u),
    };
    (v.x + u * v.width, v.y + w * v.height)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_console_puts_both_screens_in_its_cutouts_and_takes_their_touches() {
        let set = Advanced::parse(r#"{"layout":"top_only","screen_rotation":"clockwise","stretch":true,"stereo":"side_by_side"}"#).unwrap();
        assert_eq!(console(set.clone(), None), set);
        let shown = console(set, Some([[0.0, 0.05, 1.0], [0.1, 0.4, 0.8]]));
        let places = places(&shown, 1000, 2000, true);
        let at = |want: Shown| places.iter().find(|(_, shown)| *shown == want).unwrap().0;
        let near = |v: Viewport, want: [f32; 4]| [v.x, v.y, v.width, v.height].iter().zip(want).all(|(a, b)| (a - b).abs() < 0.1);
        assert!(near(at(Shown::Top), [0.0, 100.0, 1000.0, 600.0]));
        assert!(near(at(Shown::Bottom), [100.0, 800.0, 800.0, 600.0]));
        assert_eq!(touch(&shown, 1000, 2000, 500.0, 1100.0), Some((160, 120)));
        assert_eq!(touch(&shown, 1000, 2000, 500.0, 300.0), None);
        // swapped, the top cut-out holds the bottom screen and its touches
        let swapped = Advanced { swap_screens: true, ..shown };
        assert_eq!(touch(&swapped, 1000, 2000, 500.0, 400.0), Some((160, 120)));
        assert_eq!(touch(&swapped, 1000, 2000, 500.0, 1100.0), None);
    }
    #[test]
    fn physical_displays_split_swap_and_restore_configured_layout() {
        for swap in [false, true] {
            let settings = Advanced {
                dual_display: true,
                swap_screens: swap,
                stereo: StereoMode::Anaglyph,
                ..Advanced::default()
            };
            for external in [false, true] {
                let split = display(&settings, external, true);
                let places = places(&split, 1280, 720, true);
                let bottom = places.iter().find(|(_, shown)| *shown == Shown::Bottom);
                assert_eq!(bottom.is_some(), external != swap);
                if let Some((v, _)) = bottom {
                    assert_eq!(
                        touch(
                            &split,
                            1280,
                            720,
                            v.x + v.width * (160.5 / 320.0),
                            v.y + v.height * (120.5 / 240.0)
                        ),
                        Some((160, 120))
                    );
                } else {
                    assert_eq!(touch(&split, 1280, 720, 640.0, 360.0), None);
                }
            }
            assert_eq!(display(&settings, false, false), settings);
        }
        let settings = Advanced::default();
        assert_eq!(display(&settings, false, true), settings);
    }
    #[test]
    fn physical_displays_have_independent_stretch() {
        let settings = Advanced {
            dual_display: true,
            external_stretch: true,
            ..Advanced::default()
        };
        let main = places(&display(&settings, false, true), 1280, 720, false)[0].0;
        let external = places(&display(&settings, true, true), 1280, 720, false)[0].0;
        assert!(main.width < 1280.0);
        assert_eq!(
            (external.x, external.y, external.width, external.height),
            (0.0, 0.0, 1280.0, 720.0)
        );
        let settings = Advanced {
            stretch: true,
            external_stretch: false,
            ..settings
        };
        assert_eq!(
            places(&display(&settings, false, true), 1280, 720, false)[0]
                .0
                .width,
            1280.0
        );
        assert!(
            places(&display(&settings, true, true), 1280, 720, false)[0]
                .0
                .width
                < 1280.0
        );
    }
    #[test]
    fn every_layout_uses_the_drawn_bottom_viewport_for_touch() {
        for layout in [
            Layout::Stacked,
            Layout::SideBySide,
            Layout::TopOnly,
            Layout::BottomOnly,
            Layout::LargeTop,
            Layout::Hybrid,
            Layout::Custom,
        ] {
            for swap in [false, true] {
                for stretch in [false, true] {
                    let settings = Advanced {
                        layout,
                        swap_screens: swap,
                        stretch,
                        ..Advanced::default()
                    };
                    let bottom = places(&settings, 1280, 720, false)
                        .into_iter()
                        .find(|(_, shown)| *shown == Shown::Bottom);
                    if let Some((v, _)) = bottom {
                        assert_eq!(
                            touch(
                                &settings,
                                1280,
                                720,
                                v.x + v.width * (160.5 / 320.0),
                                v.y + v.height * (120.5 / 240.0)
                            ),
                            Some((160, 120))
                        );
                    } else {
                        assert_eq!(touch(&settings, 1280, 720, 640.0, 360.0), None);
                    }
                }
            }
        }
    }
    #[test]
    fn touch_follows_the_gap_and_the_small_screen_size() {
        // stacked with a 40 px gap fills 400x520 at scale 1: the bottom screen's
        // centre is 40 lower than without it
        let settings = Advanced {
            screen_gap: 40,
            ..Advanced::default()
        };
        assert_eq!(touch(&settings, 400, 520, 200.5, 400.5), Some((160, 120)));
        assert_eq!(touch(&Advanced::default(), 400, 520, 200.5, 400.5), Some((160, 140)));
        // large top at 100% shows the bottom screen at console size beside the top
        let settings = Advanced {
            layout: Layout::LargeTop,
            small_screen: 100,
            ..Advanced::default()
        };
        assert_eq!(touch(&settings, 720, 240, 560.5, 120.5), Some((160, 120)));
        // hybrid at 1920x1080: the bottom screen is 1344,540 512x384 under the
        // small top copy, which takes no touch
        let settings = Advanced {
            layout: Layout::Hybrid,
            ..Advanced::default()
        };
        assert_eq!(touch(&settings, 1920, 1080, 1600.8, 732.8), Some((160, 120)));
        assert_eq!(touch(&settings, 1920, 1080, 1600.0, 348.0), None);
        // custom at 1920x1080: the bottom screen 36% wide at 32%,50% is 614.4,540
        // 691.2x518.4, centre 960,799.2; the top screen above it takes no touch
        let settings = Advanced {
            layout: Layout::Custom,
            ..Advanced::default()
        };
        assert_eq!(touch(&settings, 1920, 1080, 961.0, 800.0), Some((160, 120)));
        assert_eq!(touch(&settings, 1920, 1080, 960.0, 200.0), None);
        // where it overlaps the top screen, touch still goes to the bottom one
        let settings = Advanced {
            layout: Layout::Custom,
            top_size: 100,
            ..settings
        };
        assert_eq!(touch(&settings, 1920, 1080, 961.0, 800.0), Some((160, 120)));
    }
    #[test]
    fn rotated_screens_stay_inside_and_touch_turns_with_them() {
        // where the console's top-left corner shows in the turned bottom screen, as shares of it
        for (rotation, corner) in [
            (ScreenRotation::Normal, (0.0, 0.0)),
            (ScreenRotation::Clockwise, (1.0, 0.0)),
            (ScreenRotation::UpsideDown, (1.0, 1.0)),
            (ScreenRotation::Counterclockwise, (0.0, 1.0)),
        ] {
            let settings = Advanced {
                screen_rotation: rotation,
                ..Advanced::default()
            };
            let places = places(&settings, 1920, 1080, false);
            for (v, _) in &places {
                assert!(v.x >= 0.0 && v.y >= 0.0 && v.x + v.width <= 1920.0 && v.y + v.height <= 1080.0, "{rotation:?}");
                assert_eq!(v.height > v.width, orientation(&settings).is_portrait(), "{rotation:?}");
            }
            let v = places.iter().find(|(_, s)| *s == Shown::Bottom).unwrap().0;
            // half a console pixel in from the corner, along the window's axes
            let (cx, cy) = (corner.0 * v.width, corner.1 * v.height);
            let inward = |at: f32, size: f32| if at == 0.0 { 0.5 } else { -0.5 } * size;
            let (px, py) = if orientation(&settings).is_portrait() { (v.width / 240.0, v.height / 320.0) } else { (v.width / 320.0, v.height / 240.0) };
            let (x, y) = (v.x + cx + inward(cx, px), v.y + cy + inward(cy, py));
            assert_eq!(touch(&settings, 1920, 1080, x, y), Some((0, 0)), "{rotation:?}");
            let (x, y) = point(&settings, v, [160.5, 120.5]);
            assert_eq!(touch(&settings, 1920, 1080, x, y), Some((160, 120)), "{rotation:?}");
            let (x, y) = point(&settings, v, [300.5, 20.5]);
            assert_eq!(touch(&settings, 1920, 1080, x, y), Some((300, 20)), "{rotation:?}");
            assert_eq!(touch(&settings, 1920, 1080, v.x - 1.0, v.y), None, "{rotation:?}");
        }
    }
    /// every layout, swap, turn and scaling mode, in landscape and portrait windows: the middle of the drawn bottom
    /// screen is the console's middle, its corners are the console's turned corners and nothing outside it is touch.
    #[test]
    fn touch_maps_every_layout_swap_turn_and_scaling_through_the_drawn_bottom_screen() {
        let layouts = [Layout::Stacked, Layout::SideBySide, Layout::TopOnly, Layout::BottomOnly, Layout::LargeTop, Layout::Hybrid, Layout::Custom];
        let turns = [ScreenRotation::Normal, ScreenRotation::Clockwise, ScreenRotation::UpsideDown, ScreenRotation::Counterclockwise];
        let mut checked = 0;
        for layout in layouts {
            // Hybrid and Large top place the small screens by size: the three ends of its range
            for small_screen in if matches!(layout, Layout::Hybrid | Layout::LargeTop) { [25, 50, 100] } else { [50, 50, 50] } {
                for swap_screens in [false, true] {
                    for screen_rotation in turns {
                        for integer_scale in [false, true] {
                            for (width, height) in [(1920u32, 1080u32), (1080, 1920)] {
                                let settings = Advanced { layout, small_screen, swap_screens, screen_rotation, integer_scale, ..Advanced::default() };
                                let name = format!("{layout:?} small {small_screen} swap {swap_screens} {screen_rotation:?} integer {integer_scale} {width}x{height}");
                                let touch_at = |x: f32, y: f32| touch(&settings, width, height, x, y);
                                let Some((v, _)) = places(&settings, width, height, true).into_iter().find(|(_, shown)| *shown == Shown::Bottom) else {
                                    assert_eq!(touch_at(width as f32 / 2.0, height as f32 / 2.0), None, "{name}");
                                    continue;
                                };
                                checked += 1;
                                let (x, y) = point(&settings, v, [160.0, 120.0]);
                                let hit = touch_at(x, y).unwrap_or_else(|| panic!("{name}: the middle is not touch"));
                                assert!((i32::from(hit.0) - 160).abs() <= 1 && (i32::from(hit.1) - 120).abs() <= 1, "{name}: middle {hit:?}");
                                // window pixels a console pixel spans: the corners 5 window pixels in are about 5 / scale console pixels in
                                let scale = if orientation(&settings).is_portrait() { v.width / 240.0 } else { v.width / 320.0 };
                                let reach = (5.0 / scale).ceil() as i32 + 1;
                                for (cx, cy) in [(0.0f32, 0.0f32), (320.0, 0.0), (0.0, 240.0), (320.0, 240.0)] {
                                    let (corner_x, corner_y) = point(&settings, v, [cx, cy]);
                                    let (middle_x, middle_y) = point(&settings, v, [160.0, 120.0]);
                                    // 5 window pixels from the corner towards the middle, along each axis
                                    let (x, y) = (corner_x + (middle_x - corner_x).signum() * 5.0, corner_y + (middle_y - corner_y).signum() * 5.0);
                                    let hit = touch_at(x, y).unwrap_or_else(|| panic!("{name}: corner ({cx}, {cy}) is not touch"));
                                    assert!(hit.0 < 320 && hit.1 < 240, "{name}: {hit:?}");
                                    let near = |value: u16, edge: f32| (i32::from(value) - edge as i32).abs() <= reach;
                                    assert!(near(hit.0, cx.min(319.0)) && near(hit.1, cy.min(239.0)), "{name}: corner ({cx}, {cy}) gave {hit:?}");
                                }
                                for (x, y) in [(v.x - 1.0, v.y + v.height / 2.0), (v.x + v.width + 1.0, v.y + v.height / 2.0), (v.x + v.width / 2.0, v.y - 1.0), (v.x + v.width / 2.0, v.y + v.height + 1.0)] {
                                    assert_eq!(touch_at(x, y), None, "{name}: ({x}, {y}) is outside the bottom screen");
                                }
                            }
                        }
                    }
                }
            }
        }
        assert!(checked > 300, "{checked}");
    }
    #[test]
    fn enlarging_on_the_console_trades_the_cut_outs_as_swap_screens_does() {
        // cut-outs: the top screen's above, the bottom screen's below
        let cut = Some([[0.25, 0.0, 0.5], [0.3, 0.6, 0.4]]);
        for layout in [Layout::Stacked, Layout::Inset, Layout::Custom] {
            let shown = console(Advanced { layout, ..Advanced::default() }, cut);
            let big = enlarged(&shown, true);
            assert_eq!(big, Advanced { swap_screens: true, ..shown.clone() });
            let (before, after) = (places(&shown, 1000, 1000, false), places(&big, 1000, 1000, false));
            assert_eq!((before[0].1, after[0].1), (Shown::Top, Shown::Bottom));
            assert_eq!((before[1].1, after[1].1), (Shown::Bottom, Shown::Top));
            // fitted into the other's cut-out with the picture's shape kept
            for (v, shown) in &after {
                let width = if *shown == Shown::Bottom { 320.0 } else { 400.0 };
                assert!((v.width / v.height - width / 240.0).abs() < 0.01, "{v:?}");
            }
            // touches follow the bottom screen
            let middle = |v: &Viewport| (v.x + v.width / 2.0, v.y + v.height / 2.0);
            let (upper, lower) = (middle(&after[0].0), middle(&after[1].0));
            assert_eq!(touch(&big, 1000, 1000, upper.0, upper.1), Some((160, 120)));
            assert_eq!(touch(&big, 1000, 1000, lower.0, lower.1), None);
            assert_eq!(touch(&shown, 1000, 1000, lower.0, lower.1), Some((160, 120)));
            // and with Swap screens already on, enlarging puts them back
            assert!(!enlarged(&big, true).swap_screens);
        }
    }
    #[test]
    fn enlarging_swaps_the_inset_with_the_big_screen_and_touch_follows() {
        let inset = Advanced { layout: Layout::Inset, ..Advanced::default() };
        assert_eq!(enlarged(&inset, false), inset);
        let big = enlarged(&inset, true);
        assert_eq!(places(&big, 1280, 720, false)[0].1, Shown::Bottom);
        assert_eq!(touch(&inset, 1280, 720, 640.0, 360.0), None);
        assert_eq!(touch(&big, 1280, 720, 640.0, 360.0), Some((160, 120)));
        for layout in [Layout::Stacked, Layout::SideBySide] {
            let settings = Advanced { layout, ..Advanced::default() };
            let big = enlarged(&settings, true);
            assert_eq!((big.layout, big.swap_screens), (Layout::LargeTop, true));
        }
        let custom = Advanced { layout: Layout::Custom, ..Advanced::default() };
        assert_eq!(enlarged(&custom, true), custom);
        let top = Advanced { layout: Layout::TopOnly, ..Advanced::default() };
        assert_eq!(places(&enlarged(&top, true), 1280, 720, false)[0].1, Shown::Bottom);
    }
    #[test]
    fn the_inset_lies_in_its_corner_over_the_big_screen_and_takes_the_touch_there() {
        // 1280x720: the top screen 1200x720 centred at 40, or the bottom one 960x720 at 160;
        // the inset 25% of the width, 320 wide
        for (corner, right, lower) in [
            (InsetCorner::TopRight, true, false),
            (InsetCorner::TopLeft, false, false),
            (InsetCorner::BottomRight, true, true),
            (InsetCorner::BottomLeft, false, true),
        ] {
            for swap_screens in [false, true] {
                let settings = Advanced { layout: Layout::Inset, inset_corner: corner, inset_size: 25, swap_screens, ..Advanced::default() };
                let drawn = places(&settings, 1280, 720, false);
                let (main, inset) = (drawn[0], drawn[1]);
                let (big, small) = if swap_screens { (Shown::Bottom, Shown::Top) } else { (Shown::Top, Shown::Bottom) };
                assert_eq!((main.1, inset.1), (big, small), "the inset is drawn last");
                let height = if swap_screens { 192.0 } else { 240.0 };
                assert_eq!((inset.0.width, inset.0.height), (320.0, height));
                assert_eq!((inset.0.x, inset.0.y), (if right { 960.0 } else { 0.0 }, if lower { 720.0 - height } else { 0.0 }));
                assert_eq!((main.0.y, main.0.height, main.0.width), (0.0, 720.0, if swap_screens { 960.0 } else { 1200.0 }));
                let inside = touch(&settings, 1280, 720, inset.0.x + 160.5, inset.0.y + height / 2.0);
                let middle = touch(&settings, 1280, 720, 640.0, 360.0);
                if swap_screens {
                    // the top screen's inset covers the bottom one and takes its touches away
                    assert_eq!((inside, middle), (None, Some((160, 120))));
                    let under = (inset.0.x.max(main.0.x) + 1.0, inset.0.y + 1.0);
                    assert!(under.0 < main.0.x + main.0.width);
                    assert_eq!(touch(&settings, 1280, 720, under.0, under.1), None);
                } else {
                    assert_eq!((inside, middle), (Some((160, 120)), None));
                }
            }
        }
    }
    #[test]
    fn the_inset_turns_stretches_and_scales_with_the_rest() {
        let base = Advanced { layout: Layout::Inset, ..Advanced::default() };
        // stretched, the big screen is the window; the inset keeps its shape
        let drawn = places(&Advanced { stretch: true, swap_screens: true, ..base.clone() }, 1280, 720, false);
        assert_eq!((drawn[0].0.x, drawn[0].0.y, drawn[0].0.width, drawn[0].0.height), (0.0, 0.0, 1280.0, 720.0));
        assert!((drawn[1].0.width / drawn[1].0.height - 400.0 / 240.0).abs() < 0.01);
        // whole numbers: 1920x1080 shows the top screen at 4 and the 537 px inset at 1
        let drawn = places(&Advanced { integer_scale: true, ..base.clone() }, 1920, 1080, false);
        assert_eq!((drawn[0].0.width, drawn[0].0.height, drawn[1].0.width, drawn[1].0.height), (1600.0, 960.0, 320.0, 240.0));
        for screen_rotation in [ScreenRotation::Normal, ScreenRotation::Clockwise, ScreenRotation::UpsideDown, ScreenRotation::Counterclockwise] {
            for stereo in [StereoMode::Off, StereoMode::SideBySide, StereoMode::HalfSideBySide, StereoMode::Anaglyph] {
                for swap_screens in [false, true] {
                    let settings = Advanced { screen_rotation, stereo, swap_screens, ..base.clone() };
                    let name = format!("{screen_rotation:?} {stereo:?} swap {swap_screens}");
                    let drawn = places(&settings, 1920, 1080, true);
                    for (v, _) in &drawn {
                        assert!(v.x >= -0.01 && v.y >= -0.01 && v.x + v.width <= 1920.01 && v.y + v.height <= 1080.01, "{name} {v:?}");
                    }
                    for pair in drawn.chunks(2) {
                        assert!(pair[0].0.width * pair[0].0.height > pair[1].0.width * pair[1].0.height, "{name}: the big one first");
                    }
                    for (v, shown) in &drawn {
                        if *shown == Shown::Bottom {
                            let (x, y) = point(&settings, *v, [200.5, 150.5]);
                            let hit = touch(&settings, 1920, 1080, x, y);
                            // the big bottom screen may be under the inset there
                            assert!(hit == Some((200, 150)) || (swap_screens && hit.is_none()), "{name}: {hit:?}");
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn stretch_fills_display_and_stereo_bottoms_both_accept_touch() {
        let settings = Advanced {
            layout: Layout::TopOnly,
            stretch: true,
            ..Advanced::default()
        };
        let v = places(&settings, 1280, 720, false)[0].0;
        assert_eq!((v.x, v.y, v.width, v.height), (0.0, 0.0, 1280.0, 720.0));
        let settings = Advanced {
            stereo: StereoMode::SideBySide,
            swap_screens: true,
            ..Advanced::default()
        };
        let places = places(&settings, 1280, 720, true);
        assert!(places.iter().any(|(_, s)| *s == Shown::Top));
        assert!(places.iter().any(|(_, s)| *s == Shown::Right));
        assert_eq!(
            places.iter().filter(|(_, s)| *s == Shown::Bottom).count(),
            2
        );
        for (v, shown) in places {
            if shown == Shown::Bottom {
                assert_eq!(
                    touch(
                        &settings,
                        1280,
                        720,
                        v.x + v.width * (160.5 / 320.0),
                        v.y + v.height * (120.5 / 240.0)
                    ),
                    Some((160, 120))
                );
            }
        }
        for (mode, expected) in [
            (Filter::Smooth, ScreenFilter::Smooth),
            (Filter::Sharp, ScreenFilter::Sharp),
            (Filter::Pixels, ScreenFilter::Pixels),
        ] {
            assert_eq!(
                filter(&Advanced {
                    filter: mode,
                    ..Advanced::default()
                }),
                expected
            );
        }
    }
}
