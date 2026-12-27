//! How the arrangement of the displays is shown: everything to the same scale and
//! as large as there is space for. Where they stand is up to [`lan_mouse_ipc::layout`].

use lan_mouse_ipc::layout::{Point, Rect, bounds};

/// space around everything
const MARGIN: f32 = 32.;
/// the longest edge of a display, if there is a lot of space
const MAX_EDGE: f32 = 280.;

/// an area of the window
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Converts between the coordinates of the displays and those of the window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
    scale: f32,
    /// where the origin of the displays is
    x: f32,
    y: f32,
}

impl Fit {
    /// Shows all displays and devices in the middle of the available space, with space
    /// for each device on every side of the displays. This is needed while one is
    /// dragged, but if it was only there then, everything would move below the cursor.
    pub fn new(width: f32, height: f32, displays: &[Rect], devices: &[Rect]) -> Self {
        let desk = bounds(displays).unwrap_or(Rect::new(0, 0, 1, 1));
        let (x, y) = devices.iter().fold((0, 0), |(x, y), device| {
            (x.max(device.width), y.max(device.height))
        });
        let (across, down) = (desk.width + 2 * x, desk.height + 2 * y);
        let around = Rect::new(desk.x - x, desk.y - y, across, down);
        let rects = || displays.iter().chain(devices).copied();
        let all: Vec<_> = rects().chain([around]).collect();
        let all = bounds(&all).unwrap_or(around);
        let longest = rects().map(|r| r.width.max(r.height)).max();
        let along = |space: f32, length: i32| (space - 2. * MARGIN).max(1.) / length.max(1) as f32;
        let scale = along(width, all.width)
            .min(along(height, all.height))
            .min(MAX_EDGE / longest.unwrap_or(1).max(1) as f32);
        let origin = |space: f32, start: i32, length: i32| {
            space / 2. - (start as f32 + length as f32 / 2.) * scale
        };
        Self {
            scale,
            x: origin(width, all.x, all.width),
            y: origin(height, all.y, all.height),
        }
    }

    /// Edges which touch are at the same pixel.
    pub fn area(&self, rect: &Rect) -> Area {
        let x = |x: i32| (self.x + x as f32 * self.scale).round();
        let y = |y: i32| (self.y + y as f32 * self.scale).round();
        let (left, top) = (x(rect.x), y(rect.y));
        Area {
            x: left,
            y: top,
            width: x(rect.x + rect.width) - left,
            height: y(rect.y + rect.height) - top,
        }
    }

    pub fn point(&self, x: f32, y: f32) -> Point {
        Point {
            x: ((x - self.x) / self.scale).round() as i32,
            y: ((y - self.y) / self.scale).round() as i32,
        }
    }

    pub fn length(&self, pixels: f32) -> i32 {
        (pixels / self.scale).round() as i32
    }
}

/// How much of a device there is space for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Room {
    /// icon above name and status
    Full,
    /// name and status
    Text,
    Name,
    /// The rest is only in the tooltip.
    Icon,
    Nothing,
}

impl Room {
    pub fn of(area: &Area) -> Self {
        let fits = |width, height| area.width >= width && area.height >= height;
        if fits(110., 88.) {
            Self::Full
        } else if fits(72., 54.) {
            Self::Text
        } else if fits(48., 30.) {
            Self::Name
        } else if fits(22., 22.) {
            Self::Icon
        } else {
            Self::Nothing
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAPTOP: Rect = Rect::new(0, 0, 1500, 1000);

    #[test]
    fn everything_is_visible_and_to_scale() {
        let cases = [
            vec![LAPTOP],
            vec![LAPTOP, Rect::new(1500, -600, 2560, 1440)],
            vec![LAPTOP, Rect::new(-1920, 200, 1920, 1080)],
            [LAPTOP]
                .into_iter()
                .chain((0..12).map(|i| Rect::new(1500, i * 1080 - 5000, 1920, 1080)))
                .collect(),
        ];
        // the usual and the smallest window, and one which is not measured yet
        for (width, height) in [(575., 502.), (455., 462.), (1400., 900.), (0., 0.)] {
            for rects in &cases {
                let (displays, devices) = rects.split_at(1);
                let fit = Fit::new(width, height, displays, devices);
                // wherever one of them is dragged to
                let landings = devices.iter().flat_map(|d| {
                    [
                        Rect::new(-d.width, -d.height, d.width, d.height),
                        Rect::new(LAPTOP.width, LAPTOP.height, d.width, d.height),
                    ]
                });
                for rect in rects.iter().copied().chain(landings) {
                    let area = fit.area(&rect);
                    if width > 0. {
                        assert!(area.x >= 0. && area.x + area.width <= width, "{area:?}");
                        assert!(area.y >= 0. && area.y + area.height <= height, "{area:?}");
                        let ratio = rect.width as f32 / rect.height as f32;
                        // rounded to pixels
                        assert!((area.width - area.height * ratio).abs() < 3., "{area:?}");
                    }
                    assert!(area.width <= MAX_EDGE + 1. && area.height <= MAX_EDGE + 1.);
                }
            }
        }
    }

    #[test]
    fn touching_displays_touch_in_the_window() {
        let right = Rect::new(1500, 333, 1111, 777);
        let fit = Fit::new(575., 502., &[LAPTOP], &[right]);
        let (laptop, right) = (fit.area(&LAPTOP), fit.area(&right));
        assert_eq!(laptop.x + laptop.width, right.x);
    }

    #[test]
    fn points_of_the_window_are_converted_back() {
        let fit = Fit::new(575., 502., &[LAPTOP], &[Rect::new(-1920, 200, 1920, 1080)]);
        for (x, y) in [(0, 0), (1500, 1000), (-1920, 200)] {
            let area = fit.area(&Rect::new(x, y, 10, 10));
            let point = fit.point(area.x, area.y);
            let pixel = fit.length(1.);
            assert!((point.x - x).abs() <= pixel && (point.y - y).abs() <= pixel);
        }
    }

    #[test]
    fn small_displays_show_less() {
        let room = |width, height| {
            Room::of(&Area {
                x: 0.,
                y: 0.,
                width,
                height,
            })
        };
        assert_eq!(room(180., 100.), Room::Full);
        assert_eq!(room(100., 56.), Room::Text);
        assert_eq!(room(60., 34.), Room::Name);
        assert_eq!(room(39., 22.), Room::Icon);
        assert_eq!(room(16., 9.), Room::Nothing);
    }
}
