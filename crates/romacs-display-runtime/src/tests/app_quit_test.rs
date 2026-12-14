use super::*;

#[test]
fn a_request_to_quit_goes_to_lisp_as_ns_power_off_and_waits() {
    let (input, events) = crossbeam_channel::bounded(4);
    assert_eq!(ask_lisp_to_quit(&input, false), QuitAnswer::Later);
    let event = events.try_recv().expect("the request is queued");
    assert!(matches!(
        event,
        InputEvent::Key { key: FrontendKey::Event("ns-power-off"), modifiers: 0, pressed: true, emacs_frame_id: 0 }
    ));
}

#[test]
fn a_second_request_while_lisp_decides_the_first_is_refused_and_not_queued() {
    let (input, events) = crossbeam_channel::bounded(4);
    assert_eq!(ask_lisp_to_quit(&input, true), QuitAnswer::Cancel);
    assert!(events.is_empty());
}

#[test]
fn a_full_queue_drops_the_request_and_stays() {
    let (input, events) = crossbeam_channel::bounded(1);
    input.send(quit_event()).unwrap();
    assert_eq!(ask_lisp_to_quit(&input, false), QuitAnswer::Cancel);
    assert_eq!(events.len(), 1);
}

#[test]
fn with_no_reader_the_answer_waits_for_the_session_s_own_end() {
    let (input, events) = crossbeam_channel::bounded(4);
    drop(events);
    assert_eq!(ask_lisp_to_quit(&input, false), QuitAnswer::Later);
}
