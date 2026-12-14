use super::*;

#[test]
fn each_name_makes_its_request() {
    assert_eq!(InputSourceRequest::from_name("current", None), Ok(InputSourceRequest::Current));
    assert_eq!(InputSourceRequest::from_name("ascii-capable-p", None), Ok(InputSourceRequest::CurrentIsAsciiCapable));
    assert_eq!(InputSourceRequest::from_name("list", None), Ok(InputSourceRequest::List));
    assert_eq!(InputSourceRequest::from_name("language", None), Ok(InputSourceRequest::Language));
    assert_eq!(InputSourceRequest::from_name("select-ascii-capable", None), Ok(InputSourceRequest::SelectAsciiCapable));
    assert_eq!(
        InputSourceRequest::from_name("select", Some("com.apple.keylayout.ABC")),
        Ok(InputSourceRequest::Select("com.apple.keylayout.ABC".into()))
    );
    assert_eq!(
        InputSourceRequest::from_name("for-language", Some("ja-JP")),
        Ok(InputSourceRequest::ForLanguage("ja-JP".into()))
    );
    assert_eq!(InputSourceRequest::from_name("select-language", Some("ja")), Ok(InputSourceRequest::SelectLanguage("ja".into())));
}

#[test]
fn only_the_requests_that_take_a_string_read_one() {
    for name in ["for-language", "select", "select-language"] {
        assert!(InputSourceRequest::takes_argument(name), "{name}");
    }
    for name in ["current", "ascii-capable-p", "list", "language", "select-ascii-capable", "toggle"] {
        assert!(!InputSourceRequest::takes_argument(name), "{name}");
    }
    assert_eq!(InputSourceRequest::from_name("current", Some("ignored")), Ok(InputSourceRequest::Current));
}

#[test]
fn reads_of_the_selected_source_are_answered_from_the_kept_one() {
    let kept = SelectedSource { id: Some("com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese".into()), ascii_capable: false };
    assert_eq!(
        InputSourceRequest::Current.kept_answer(Some(&kept)),
        Some(InputSourceAnswer::Text(Some("com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese".into())))
    );
    assert_eq!(InputSourceRequest::CurrentIsAsciiCapable.kept_answer(Some(&kept)), Some(InputSourceAnswer::Flag(false)));
    assert_eq!(InputSourceRequest::Current.kept_answer(None), Some(InputSourceAnswer::Text(None)));
    assert_eq!(InputSourceRequest::CurrentIsAsciiCapable.kept_answer(None), Some(InputSourceAnswer::Flag(false)));
    for asked in [InputSourceRequest::List, InputSourceRequest::Language, InputSourceRequest::SelectAsciiCapable,
                  InputSourceRequest::Select("x".into()), InputSourceRequest::SelectLanguage("ja".into())] {
        assert_eq!(asked.kept_answer(Some(&kept)), None, "{asked:?}");
    }
}

#[test]
fn no_answer_fits_each_request_and_only_selections_select() {
    assert_eq!(InputSourceRequest::List.no_answer(), InputSourceAnswer::List(Vec::new()));
    assert_eq!(InputSourceRequest::ForLanguage("ja".into()).no_answer(), InputSourceAnswer::Text(None));
    assert_eq!(InputSourceRequest::SelectLanguage("ja".into()).no_answer(), InputSourceAnswer::Flag(false));
    assert!(InputSourceRequest::SelectLanguage("ja".into()).selects());
    assert!(InputSourceRequest::SelectAsciiCapable.selects());
    assert!(!InputSourceRequest::Current.selects());
    assert!(!InputSourceRequest::ForLanguage("ja".into()).selects());
}

#[test]
fn a_request_that_takes_a_string_needs_one() {
    assert_eq!(InputSourceRequest::from_name("select", None), Err(RequestError::MissingArgument("select")));
    assert_eq!(InputSourceRequest::from_name("for-language", None), Err(RequestError::MissingArgument("for-language")));
    assert_eq!(InputSourceRequest::from_name("select-language", None), Err(RequestError::MissingArgument("select-language")));
}

#[test]
fn an_unknown_name_is_refused() {
    assert_eq!(InputSourceRequest::from_name("toggle", None), Err(RequestError::UnknownRequest("toggle".into())));
}

#[test]
fn select_finds_the_enabled_source_by_its_id() {
    let ids = [Some("com.apple.keylayout.ABC".to_owned()), None, Some("com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese".to_owned())];
    assert_eq!(position_of(&ids, "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese"), Some(2));
    assert_eq!(position_of(&ids, "com.apple.keylayout.US"), None);
}
