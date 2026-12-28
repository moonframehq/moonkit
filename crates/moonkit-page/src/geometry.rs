use {
    crate::{Error, Result},
    serde::{Deserialize, Serialize},
};

/// Coordinates beyond this are not a real page: browsers stop at about 33.5
/// million pixels, which long virtual lists do reach.
const MAX: f64 = 40_000_000.;

fn sane(value: f64) -> bool {
    value.is_finite() && value.abs() <= MAX
}

/// A place in CSS pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(try_from = "RawPoint")]
pub struct Point {
    x: f64,
    y: f64,
}

#[derive(Deserialize)]
struct RawPoint {
    x: f64,
    y: f64,
}

impl TryFrom<RawPoint> for Point {
    type Error = Error;

    fn try_from(RawPoint { x, y }: RawPoint) -> Result<Self> {
        if !sane(x) || !sane(y) {
            return Err(Error::NotOnPage);
        }
        Ok(Self { x, y })
    }
}

impl Point {
    #[must_use]
    pub fn x(self) -> f64 {
        self.x
    }

    #[must_use]
    pub fn y(self) -> f64 {
        self.y
    }
}

/// A size in CSS pixels, never negative.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(try_from = "RawSize")]
pub struct Size {
    width: f64,
    height: f64,
}

#[derive(Deserialize)]
struct RawSize {
    width: f64,
    height: f64,
}

impl TryFrom<RawSize> for Size {
    type Error = Error;

    fn try_from(RawSize { width, height }: RawSize) -> Result<Self> {
        if !sane(width) || !sane(height) || width < 0. || height < 0. {
            return Err(Error::NotOnPage);
        }
        Ok(Self { width, height })
    }
}

impl Size {
    #[must_use]
    pub fn width(self) -> f64 {
        self.width
    }

    #[must_use]
    pub fn height(self) -> f64 {
        self.height
    }
}

/// A rectangle in CSS pixels, at least one pixel each way.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(try_from = "RawRect")]
pub struct Rect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[derive(Deserialize)]
struct RawRect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl TryFrom<RawRect> for Rect {
    type Error = Error;

    fn try_from(raw: RawRect) -> Result<Self> {
        Self::new(raw.x, raw.y, raw.width, raw.height)
    }
}

impl Rect {
    /// # Errors
    ///
    /// [`Error::NotOnPage`] when it is under a pixel wide or high, or further
    /// away than any page reaches.
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Result<Self> {
        if ![x, y, width, height].into_iter().all(sane) || width < 1. || height < 1. {
            return Err(Error::NotOnPage);
        }
        Ok(Self {
            x,
            y,
            width,
            height,
        })
    }

    #[must_use]
    pub fn x(self) -> f64 {
        self.x
    }

    #[must_use]
    pub fn y(self) -> f64 {
        self.y
    }

    #[must_use]
    pub fn width(self) -> f64 {
        self.width
    }

    #[must_use]
    pub fn height(self) -> f64 {
        self.height
    }

    #[must_use]
    pub fn center(self) -> Point {
        Point {
            x: self.x + self.width / 2.,
            y: self.y + self.height / 2.,
        }
    }

    /// The part of it in a viewport of this size, or `None` when under a pixel
    /// of it is.
    #[must_use]
    pub fn within(self, viewport: Size) -> Option<Self> {
        let x = self.x.max(0.);
        let y = self.y.max(0.);
        let width = (self.x + self.width).min(viewport.width) - x;
        let height = (self.y + self.height).min(viewport.height) - y;
        Self::new(x, y, width, height).ok()
    }

    pub(crate) fn offset(self, by: Point) -> Self {
        Self {
            x: self.x + by.x,
            y: self.y + by.y,
            ..self
        }
    }
}
