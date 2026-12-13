//! What Lisp asks of macOS's keyboard input sources (`HIToolbox`'s Text
//! Input Sources, TIS), and the display's answer.
//!
//! emacs-plus's inline input-method patch gives Lisp `mac-` functions that
//! read and select the input source (lisp/ui/romacs-macos-ime.el); TIS
//! answers only on the main thread, where the display runs, so each of them
//! is one [`InputSourceRequest`], answered by an [`InputSourceAnswer`].
//! The selected source changes often and is read often, so the display
//! tells it as it changes, a [`SelectedSource`] the evaluator keeps, and
//! reads of it are answered from that without asking.
//! Which source to select is Lisp's to choose: the display only reads and
//! selects what it is named.

/// The selected keyboard input source, as the display last read it: at
/// its start, after each selection and on each change macOS reports.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SelectedSource {
    /// Its ID, as `com.apple.keylayout.ABC`; none when TIS gave none.
    pub id: Option<String>,
    /// Whether it types ASCII.
    pub ascii_capable: bool,
}

/// One request about the keyboard input sources, by the name Lisp gives it
/// (`romacs--input-source`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputSourceRequest {
    /// `current`: the selected keyboard input source's ID.
    Current,
    /// `ascii-capable-p`: whether the selected keyboard input source types
    /// ASCII.
    CurrentIsAsciiCapable,
    /// `list`: the enabled input sources' IDs, in macOS's order.
    List,
    /// `language`: the user's first preferred language, as `ja-JP`.
    Language,
    /// `for-language`: the ID of the input source macOS gives LANGUAGE.
    ForLanguage(String),
    /// `select`: select the enabled input source whose ID is the one given.
    Select(String),
    /// `select-ascii-capable`: select the ASCII-capable keyboard input
    /// source macOS last used.
    SelectAsciiCapable,
    /// `select-language`: select the input source macOS gives the user's
    /// first preferred language, when that language starts with the
    /// prefix given (as `ja`).
    SelectLanguage(String),
}

/// The display's answer to an [`InputSourceRequest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputSourceAnswer {
    /// An ID or a language, or none: `current`, `language`, `for-language`.
    Text(Option<String>),
    /// A yes or no: `ascii-capable-p`, and whether a selection took.
    Flag(bool),
    /// IDs: `list`.
    List(Vec<String>),
}

/// Why a name and argument make no [`InputSourceRequest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestError {
    /// No request has this name.
    UnknownRequest(String),
    /// The request takes a string, and none was given.
    MissingArgument(&'static str),
}

/// The names of the requests that take a string.
const TAKING_ARGUMENT: [&str; 3] = ["for-language", "select", "select-language"];

impl InputSourceRequest {
    /// The request NAME names, with ARGUMENT for those that take one.
    ///
    /// # Errors
    /// NAME names no request, or one that takes a string and has none.
    pub fn from_name(name: &str, argument: Option<&str>) -> Result<Self, RequestError> {
        let with = |make: fn(String) -> Self, name: &'static str| argument.map(|text| make(text.to_owned())).ok_or(RequestError::MissingArgument(name));
        match name {
            "current" => Ok(Self::Current),
            "ascii-capable-p" => Ok(Self::CurrentIsAsciiCapable),
            "list" => Ok(Self::List),
            "language" => Ok(Self::Language),
            "for-language" => with(Self::ForLanguage, "for-language"),
            "select" => with(Self::Select, "select"),
            "select-ascii-capable" => Ok(Self::SelectAsciiCapable),
            "select-language" => with(Self::SelectLanguage, "select-language"),
            other => Err(RequestError::UnknownRequest(other.to_owned())),
        }
    }

    /// Whether the request NAME names takes a string: the others ignore
    /// any argument.
    #[must_use]
    pub fn takes_argument(name: &str) -> bool {
        TAKING_ARGUMENT.contains(&name)
    }

    /// The answer SELECTED, the source the evaluator keeps, gives this
    /// request: `current` and `ascii-capable-p` read it, a nil and a no
    /// before the display told one. None for a request the display must
    /// be asked.
    #[must_use]
    pub fn kept_answer(&self, selected: Option<&SelectedSource>) -> Option<InputSourceAnswer> {
        match self {
            Self::Current => Some(InputSourceAnswer::Text(selected.and_then(|source| source.id.clone()))),
            Self::CurrentIsAsciiCapable => Some(InputSourceAnswer::Flag(selected.is_some_and(|source| source.ascii_capable))),
            _ => None,
        }
    }

    /// The answer of a display that cannot read the sources: no text, a
    /// no, or no IDs.
    #[must_use]
    pub fn no_answer(&self) -> InputSourceAnswer {
        match self {
            Self::Current | Self::Language | Self::ForLanguage(_) => InputSourceAnswer::Text(None),
            Self::List => InputSourceAnswer::List(Vec::new()),
            Self::CurrentIsAsciiCapable | Self::Select(_) | Self::SelectAsciiCapable | Self::SelectLanguage(_) => InputSourceAnswer::Flag(false),
        }
    }

    /// Whether the request may change the selected source.
    #[must_use]
    pub fn selects(&self) -> bool {
        matches!(self, Self::Select(_) | Self::SelectAsciiCapable | Self::SelectLanguage(_))
    }
}

/// The ID among IDS that is TARGET, by its place: what `select` picks from
/// the enabled sources. None when no enabled source has it.
#[must_use]
pub fn position_of(ids: &[Option<String>], target: &str) -> Option<usize> {
    ids.iter().position(|id| id.as_deref() == Some(target))
}

#[cfg(test)]
#[path = "tests/input_source_test.rs"]
mod tests;
