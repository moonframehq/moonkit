use serde::Deserialize;

/// Coordinates beyond this are not a real page.
const MAX: f64 = 10_000_000.;

fn sane(value: f64) -> bool {
    value.is_finite() && value.abs() <= MAX
}

#[derive(Debug, thiserror::Error)]
#[error("not a place on a page")]
pub(crate) struct NotOnPage;

/// A place in CSS pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(try_from = "RawPoint")]
#[non_exhaustive]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

#[derive(Deserialize)]
struct RawPoint {
    x: f64,
    y: f64,
}

impl TryFrom<RawPoint> for Point {
    type Error = NotOnPage;

    fn try_from(RawPoint { x, y }: RawPoint) -> Result<Self, NotOnPage> {
        if !sane(x) || !sane(y) {
            return Err(NotOnPage);
        }
        Ok(Self { x, y })
    }
}

/// A size in CSS pixels, never negative.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(try_from = "RawSize")]
#[non_exhaustive]
pub struct Size {
    pub width: f64,
    pub height: f64,
}

#[derive(Deserialize)]
struct RawSize {
    width: f64,
    height: f64,
}

impl TryFrom<RawSize> for Size {
    type Error = NotOnPage;

    fn try_from(RawSize { width, height }: RawSize) -> Result<Self, NotOnPage> {
        if !sane(width) || !sane(height) || width < 0. || height < 0. {
            return Err(NotOnPage);
        }
        Ok(Self { width, height })
    }
}

/// A rectangle in CSS pixels, at least one pixel each way.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(try_from = "RawRect")]
#[non_exhaustive]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Deserialize)]
struct RawRect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl TryFrom<RawRect> for Rect {
    type Error = NotOnPage;

    fn try_from(raw: RawRect) -> Result<Self, NotOnPage> {
        let RawRect {
            x,
            y,
            width,
            height,
        } = raw;
        if ![x, y, width, height].into_iter().all(sane) || width < 1. || height < 1. {
            return Err(NotOnPage);
        }
        Ok(Self {
            x,
            y,
            width,
            height,
        })
    }
}

impl Rect {
    #[must_use]
    pub fn center(self) -> Point {
        Point {
            x: self.x + self.width / 2.,
            y: self.y + self.height / 2.,
        }
    }

    pub(crate) fn offset(self, by: Point) -> Self {
        Self {
            x: self.x + by.x,
            y: self.y + by.y,
            ..self
        }
    }
}
