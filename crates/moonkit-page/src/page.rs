use crate::{Call, Rect, Result};

/// Takes an answer, once, on the thread that asked.
pub type Done<T> = Box<dyn FnOnce(Result<T>)>;

/// One live page, as each platform's web view gives it.
///
/// Every implementation promises:
///
/// - a call returns at once, and never waits for the page;
/// - `done` is called exactly once, on the thread that asked, later than the
///   call: with [`Error::Gone`](crate::Error::Gone) when the page closes or goes to another address
///   first, and [`Error::TimedOut`](crate::Error::TimedOut) when it never answers.
///
/// One that gives up on a page waits longer than
/// [`Action::LIMIT`](crate::Action::LIMIT): a script it gave up on still runs once
/// the page is free, and an action then refuses.
///
/// It is for a page on a thread of its own rules, such as a window's main
/// thread. An async driver needs no trait: it runs [`Call::script`] itself.
pub trait Page {
    /// What this page can do, so an app offers nothing else.
    fn abilities(&self) -> Abilities;

    /// Runs `script` in the main frame. Its value is a string, given to `done`
    /// as it is, without quotes or escapes around it.
    fn evaluate(&self, script: &str, done: Done<String>);

    /// Takes a picture, as PNG, of `area` in the viewport's CSS pixels, or of
    /// all that shows. The page may have said what `area` is, so an
    /// implementation takes only what [`Rect::within`] leaves of it in the
    /// viewport the web view itself has, and answers
    /// [`Error::NotOnPage`](crate::Error::NotOnPage) when that is nothing.
    /// [`Error::Unsupported`](crate::Error::Unsupported) without [`Abilities::pictures`].
    fn capture(&self, area: Option<Rect>, done: Done<Vec<u8>>);
}

/// Sends a [`Call`] to any [`Page`], a `dyn Page` too.
pub trait PageExt: Page {
    fn call<T: 'static>(&self, call: Call<T>, done: impl FnOnce(Result<T>) + 'static) {
        let script = call.script().to_owned();
        self.evaluate(
            &script,
            Box::new(move |answer| done(answer.and_then(|answer| call.read(&answer)))),
        );
    }
}

impl<P: Page + ?Sized> PageExt for P {}

/// What a page can do with the engine and the system it runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Abilities {
    /// [`Page::capture`] works.
    pub pictures: bool,
    pub scripts: Scripts,
}

/// Where [`Page::evaluate`] runs a script.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scripts {
    /// In a world of its own: the page can't see or change its variables.
    Isolated,
    /// Beside the page's own scripts, which can change what it sees and answers.
    Shared,
}
