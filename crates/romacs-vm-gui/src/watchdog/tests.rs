use super::*;

fn ended_at(since: u64, end: u64, first_key: u64) -> Ended {
    Ended { since, end, first_key, time: 1_800_000_000.25, spent: Meters::default(), blocked_by: Vec::new(), watched: None }
}

/// Sol's interleaving: the sampler has picked span A's stall; A ends,
/// B begins and waits in a metered poll; the sample is taken then.  A
/// never names B's poll, and names a call of its own.
#[test]
fn a_stall_names_only_a_call_its_own_span_began() {
    let (a, b) = (1_000, 2_000);
    let call = |span| Some(romacs_vm::host::Blocking { api: "poll", class: "block", since: Instant::now(), span });
    let mut stall = Stall { since: a, ..Stall::default() };
    stall.calls.push(own_call(call(b), stall.since));
    assert_eq!(stall.calls, [None], "the next span's call is not A's");
    assert_eq!(own_call(call(a), a).map(|(api, class, _)| (api, class)), Some(("poll", "block")));
    assert_eq!(own_call(call(0), a), None, "a call begun between spans is no span's");
}

#[test]
fn a_stall_reports_the_longest_key_wait() {
    let ms = 1_000_000;
    let cases = [
        ("pressed before, taken during", 80, &[][..], 1220, Some("command")),
        ("pressed and taken during", 200, &[][..], 1100, Some("key")),
        ("pressed during, taken after", 0, &[300][..], 1000, Some("key")),
        ("old key taken after", 0, &[80][..], 0, None),
        ("pressed at the end", 0, &[1300][..], 0, None),
        ("pressed at the start", 100, &[][..], 1200, Some("key")),
        ("earlier of two waits", 300, &[200][..], 1100, Some("key")),
        ("same wait from both observations", 200, &[200][..], 1100, Some("key")),
        ("command has the longer wait", 80, &[200][..], 1220, Some("command")),
        ("no keys", 0, &[][..], 0, None),
    ];
    for (case, first, later, wait, kind) in cases {
        let mut ended = ended_at(100 * ms, 1300 * ms, first * ms);
        for &ingress in later { ended.key_taken(ingress * ms); }
        assert_eq!(met(ended.since, ended.end, ended.first_key), (wait, kind), "{case}");
    }
}

#[test]
fn an_ended_stall_says_when_it_ended_even_with_no_key() {
    let ended = ended_at(1, 1_200_000_001, 0);
    let line: serde_json::Value = serde_json::from_str(&record(&Stall::default(), ended.end - ended.since, false, Some(&ended))).unwrap();
    assert_eq!(line["t"].as_f64(), Some(1_800_000_000.25), "{line}");
    assert_eq!(line["met_ms"].as_u64(), Some(0), "{line}");
    assert!(line.get("met").is_none(), "{line}");
}

#[test]
fn a_snapshot_names_its_stack_and_buffer() {
    let snapshot = serde_json::json!({"frames": [{"fn": "romacs-agent--read-journal", "argc": 2},
                                                 {"fn": {"type": "function"}}, {"fn": "romacs-server-start"}],
                                      "buffer": {"str": " *temp*", "len": 7}});
    let (frames, buffer) = stack(&snapshot);
    assert_eq!(frames, ["romacs-agent--read-journal", "<function>", "romacs-server-start"]);
    assert_eq!(buffer.as_deref(), Some(" *temp*"));
}

#[test]
fn a_record_says_how_long_and_where() {
    let stall = Stall { samples: vec![vec!["notmuch-hello".into()]], buffer: Some("*notmuch-hello*".into()), ..Stall::default() };
    let spent = Meters { cpu: 1_204_000_000, gc: 300_000_000, run_delay: Some(3_700_000_000), instructions: Some(9_000_000_000),
                         blocked_calls: 3, blocked: 4_100_000_000, major_faults: Some(12) };
    let waits = romacs_vm::host::Tally { api: "waitpid", class: "block", calls: 2, nanos: 4_000_123_456 };
    let ended = Ended { spent, blocked_by: vec![waits], ..ended_at(60_000_000, 5_219_000_000, 50_000_000) };
    let line: serde_json::Value = serde_json::from_str(&record(&stall, 5_159_000_000, false, Some(&ended))).unwrap();
    assert_eq!(line["kind"], "stall");
    assert_eq!(line["ms"], 5159);
    assert_eq!(line["cpu_ms"], 1204);
    assert_eq!(line["gc_ms"], 300);
    assert_eq!(line["run_delay_ms"], 3700);
    assert_eq!(line["instructions"], 9_000_000_000_u64);
    assert_eq!((line["blocked_calls"].as_u64(), line["blocked_ms"].as_u64(), line["major_faults"].as_u64()), (Some(3), Some(4100), Some(12)));
    assert!(line.get("host_calls").is_none(), "no call seen, none said");
    assert_eq!(line["blocked_by"], serde_json::json!([["waitpid", "block", 2, 4000.123]]));
    assert_eq!(line["during"], "session");
    assert_eq!(line["met"], "command");
    assert_eq!(line["met_ms"], 5169);
    assert_eq!(line["samples"][0][0], "notmuch-hello");
    assert!(line.get("ongoing").is_none());
    let going: serde_json::Value = serde_json::from_str(&record(&stall, 5_159_000_000, false, None)).unwrap();
    assert_eq!(going["ongoing"], true);
    for meter in ["cpu_ms", "run_delay_ms", "gc_ms", "instructions", "blocked_calls", "blocked_ms", "major_faults", "t", "met_ms", "met"] {
        assert!(going.get(meter).is_none(), "an ongoing record without a CPU clock has none of the meters: {meter}");
    }
    let clocked = Stall { cpu_ms: Some(4_900), ..Stall::default() };
    let going: serde_json::Value = serde_json::from_str(&record(&clocked, 5_159_000_000, false, None)).unwrap();
    assert_eq!(going["cpu_ms"], 4_900, "the evaluator's CPU clock is read off its thread: {going}");
    assert!(going.get("instructions").is_none() && going.get("run_delay_ms").is_none(), "{going}");
    let waited = Stall { calls: vec![None, Some(("waitpid", "block", 1800))], ..Stall::default() };
    let line: serde_json::Value = serde_json::from_str(&record(&waited, 5_159_000_000, false, Some(&ended))).unwrap();
    assert_eq!(line["host_calls"], serde_json::json!([null, ["waitpid", "block", 1800]]));
    let uncounted = Ended { spent: Meters { instructions: None, run_delay: None, major_faults: None, ..spent }, ..ended };
    let line: serde_json::Value = serde_json::from_str(&record(&stall, 5_159_000_000, false, Some(&uncounted))).unwrap();
    assert_eq!(line["cpu_ms"], 1204);
    assert!(line.get("instructions").is_none(), "no counter, no count");
    assert!(line.get("run_delay_ms").is_none(), "no statistics, no delay");
    assert!(line.get("major_faults").is_none(), "no stat file, no faults");
}

/// A span's run delay is what it grew by; unread at either end, none.
#[test]
fn a_spans_run_delay_is_the_difference() {
    let at = |delay| Meters { run_delay: delay, ..Meters::default() };
    assert_eq!(at(Some(900)).since(at(Some(600))).run_delay, Some(300));
    assert_eq!(at(None).since(at(Some(600))).run_delay, None);
    assert_eq!(at(Some(900)).since(at(None)).run_delay, None);
}

/// The meters count the calling thread's own CPU time: 20 ms computed
/// and 40 ms asleep count about 20 ms of the 60.  Read as the watchdog
/// reads them, without its shared wait hooks, which other tests drive.
#[test]
fn the_meters_count_computing_not_waiting() {
    let (start, wall) = (Meters::now(), Instant::now());
    let cpu = romacs_vm::host::thread_cpu_time();
    while romacs_vm::host::thread_cpu_time().checked_sub(cpu).unwrap() < Duration::from_millis(20) { std::hint::spin_loop(); }
    std::thread::sleep(Duration::from_millis(40));
    let (spent, wall) = (Meters::now().since(start), wall.elapsed());
    assert!(spent.cpu >= 20_000_000, "{spent:?}");
    let wall = u64::try_from(wall.as_nanos()).unwrap();
    assert!(spent.cpu + 30_000_000 <= wall, "the sleep is waiting, not CPU: {spent:?} of {wall}");
    assert_eq!(spent.gc, 0, "no collection ran on this thread");
}

/// A span past the threshold that ends between two looks is kept by
/// its wait, exactly as long as it ran; a shorter one is not.
#[test]
fn a_wait_keeps_a_stall_however_briefly_it_overran() {
    let _guard = lock_tests();
    THRESHOLD.store(1_000_000, Ordering::Relaxed);
    working();
    key_taken(EventTime::from_observed_instant(Instant::now()));
    std::thread::sleep(Duration::from_millis(2));
    let before = SystemTime::now();
    waiting();
    let after = SystemTime::now();
    working();
    waiting();
    let ended = std::mem::take(&mut *ENDED.lock().unwrap());
    HELD.store(false, Ordering::Relaxed);
    THRESHOLD.store(u64::MAX, Ordering::Relaxed);
    assert_eq!(ended.len(), 1);
    assert!(ended[0].end - ended[0].since >= 2_000_000);
    let seconds = |time: SystemTime| time.duration_since(UNIX_EPOCH).unwrap().as_secs_f64();
    assert!((seconds(before)..=seconds(after)).contains(&ended[0].time));
    let span = &ended[0];
    let line: serde_json::Value = serde_json::from_str(&record(&Stall::default(), span.end - span.since, false, Some(span))).unwrap();
    assert_eq!(line["met"], "key", "{line}");
    assert!(line["met_ms"].as_u64().unwrap() >= 2, "{line}");
}

#[test]
fn a_periodic_look_respects_the_hold() {
    let _guard = lock_tests();
    THRESHOLD.store(0, Ordering::Relaxed);
    working();
    waiting();
    THRESHOLD.store(u64::MAX, Ordering::Relaxed);
    let end = ENDED.lock().unwrap().front().unwrap().end;
    let mut watched = None;
    let early = take_ended(&mut watched, || Some(end + 499_999_999));
    let ready = take_ended(&mut watched, || Some(end + 500_000_000));
    assert!(early.is_empty(), "an ended stall is still held: {early:?}");
    assert_eq!(ready.len(), 1, "{ready:?}");
}

#[test]
fn a_key_updates_a_held_stall_until_the_watcher_takes_it() {
    let _guard = lock_tests();
    let at = Instant::now();
    let epoch = *EPOCH.get_or_init(|| at);
    let since = tick(at, epoch);
    let end = tick(at + Duration::from_secs(2), epoch);
    let key = |ms| EventTime::from_observed_instant(at + Duration::from_millis(ms));
    {
        let mut held = ENDED.lock().unwrap();
        assert!(held.is_empty());
        held.push_back(ended_at(since, end, 0));
        HELD.store(true, Ordering::Relaxed);
    }
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let watch = scope.spawn(|| {
            let mut watched = Some(Stall { since, samples: vec![vec!["blocked".into()]], ..Stall::default() });
            let early = take_ended(&mut watched, || Some(end + 499_999_999));
            barrier.wait();
            barrier.wait();
            let ready = take_ended(&mut watched, || Some(end + 500_000_000));
            barrier.wait();
            barrier.wait();
            let repeated = take_ended(&mut watched, || None);
            (early, ready, repeated)
        });
        barrier.wait();
        key_taken(key(400));
        barrier.wait();
        barrier.wait();
        key_taken(key(200));
        barrier.wait();
        let (early, ready, repeated) = watch.join().unwrap();
        assert!(early.is_empty());
        assert!(repeated.is_empty());
        assert_eq!(ready.len(), 1);
        let kept = &ready[0];
        assert_eq!(met(kept.since, kept.end, kept.first_key), (1600, Some("key")));
        assert_eq!(kept.watched.as_ref().unwrap().samples[0], ["blocked"]);
        assert!(!HELD.load(Ordering::Relaxed));
    });
}

/// A stall that ended just before the session does, with no look since
/// and the last look's record of it still kept as going: the last take
/// records it as it ended, and says nothing is going.
#[test]
fn the_last_take_records_a_stall_that_ended_since_the_last_look() {
    let _guard = lock_tests();
    THRESHOLD.store(1_000_000, Ordering::Relaxed);
    romacs_vm::host::on_stall_take(look_now, totals);
    working();
    std::thread::sleep(Duration::from_millis(2));
    look_now();
    assert!(romacs_vm::host::take_stalls(false).0.is_empty(), "nothing ended yet");
    waiting();
    let (lines, _) = romacs_vm::host::take_stalls(true);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(!lines[0].contains("ongoing"), "{}", lines[0]);
    assert!(romacs_vm::host::take_stalls(true).0.is_empty(), "the last take cannot repeat it");
    THRESHOLD.store(u64::MAX, Ordering::Relaxed);
}

/// A late cooperative inspection answered after the stall ended (or in a
/// later span) is dropped and never blames another command.
#[test]
fn a_late_cooperative_answer_for_another_span_is_dropped() {
    let _guard = lock_tests();
    let g1 = romacs_vm::host::inspect_raise();
    let mut stall = Stall { since: 1_000, requests: 1, asked: Some(g1), asked_in: Some("lisp"), ..Stall::default() };
    let report = |stall: &Stall| serde_json::from_str::<serde_json::Value>(&record(stall, 1_000, false, None)).unwrap();
    assert_eq!(report(&stall)["sample_missing"], "no-answer-yet");
    romacs_vm::host::set_span(2_000);
    romacs_vm::host::inspect_publish(g1, r#"{"frames":[{"fn":"next-cmd"}]}"#.into());
    stall.collect();
    assert!(stall.samples.is_empty(), "reply from span 2000 must not blame span 1000");
    assert!(stall.asked.is_none());

    assert_eq!(report(&stall)["sample_missing"], "other-span");
    assert_eq!(report(&stall)["sample_answers"], 0);
    stall.requests += 1;
    let g2 = romacs_vm::host::inspect_raise();
    stall.asked = Some(g2);
    stall.asked_in = Some("lisp");
    romacs_vm::host::set_span(1_000);
    romacs_vm::host::inspect_publish(g2, r#"{"frames":[{"fn":"own-cmd"}]}"#.into());
    stall.collect();
    romacs_vm::host::set_span(0);
    assert_eq!(stall.samples, vec![vec!["own-cmd".to_owned()]]);
    assert_eq!(stall.sample_info[0]["in"], "lisp");
    let line = report(&stall);
    assert_eq!(line["span"], 1_000);
    assert_eq!(line["sample_requests"], 2);
    assert_eq!(line["sample_answers"], 1);
    assert!(line.get("sample_missing").is_none());
}

/// A stall going on is said at 10 s, 30 s, then each minute.
#[test]
fn an_ongoing_stall_is_said_again_and_again() {
    let due: Vec<u64> = (0..5).map(|said| said_due(said).as_secs()).collect();
    assert_eq!(due, [10, 30, 90, 150, 210]);
    let mut times = 0;
    let second = 1_000_000_000;
    assert!(!said(&mut times, 9 * second));
    assert!(said(&mut times, 10 * second) && !said(&mut times, 11 * second));
    assert!(said(&mut times, 100 * second), "looked at late: said once");
    assert_eq!(times, 3, "past 10, 30 and 90 s");
}

/// A stall's time is the stall's: once it ends, the window after it is
/// judged afresh, no busy stretch dated from before it.
#[test]
fn a_stall_is_not_said_busy_after_it_ends() {
    let _guard = lock_tests();
    let second = 1_000_000_000;
    let (mut stall, mut busy) = (None, busy::Watch::NONE);
    SINCE.store(0, Ordering::Relaxed);
    let start = now();
    assert!(busy::look(&mut busy, span::read_at(start)).is_none());
    THRESHOLD.store(1, Ordering::Relaxed);
    SINCE.store(start, Ordering::Relaxed);
    look(&mut stall, &mut busy, 0, false);
    assert!(stall.is_some(), "a stall is watched");
    SINCE.store(0, Ordering::Relaxed);
    BUSY.fetch_add(20 * second, Ordering::Relaxed);
    assert!(busy::look(&mut busy, span::read_at(start + 21 * second)).is_none(), "the stall's 20 s are not a stretch");
    assert!(busy::look(&mut busy, span::read_at(start + 22 * second)).is_none(), "nor the idle second after");
    THRESHOLD.store(u64::MAX, Ordering::Relaxed);
}

/// A stall that began and ended between two looks, never seen running
/// past the threshold, is no busy stretch either: its end alone
/// discards the window it fell in.
#[test]
fn a_stall_ended_unseen_between_looks_is_not_said_busy() {
    let _guard = lock_tests();
    let second = 1_000_000_000;
    let mut busy = busy::Watch::NONE;
    SINCE.store(0, Ordering::Relaxed);
    let start = now();
    assert!(busy::look(&mut busy, span::read_at(start)).is_none());
    THRESHOLD.store(1, Ordering::Relaxed);
    working();
    waiting();
    THRESHOLD.store(u64::MAX, Ordering::Relaxed);
    ENDED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
    HELD.store(false, Ordering::Relaxed);
    // The stall's 10 s, as its end counted them.
    BUSY.fetch_add(10 * second, Ordering::Relaxed);
    assert!(busy::look(&mut busy, span::read_at(start + 10 * second)).is_none(), "the stall's time is not a stretch");
    assert!(busy::look(&mut busy, span::read_at(start + 11 * second)).is_none(), "nor the idle second after");
}

/// One look judges a stall and a busy window at the one tick its span
/// was read at.  A span begun 9 s into a busy stretch, read at 9.995 s,
/// is short of a stall then, and the stretch short of being said.  It
/// ends a stall at 10.010 s; the look at 10.020 s drops the stretch.
/// Neither is said as a busy stretch.
#[test]
fn one_look_judges_a_stall_and_a_busy_window_at_one_tick() {
    let _guard = lock_tests();
    let (second, ms) = (1_000_000_000, 1_000_000);
    THRESHOLD.store(second, Ordering::Relaxed);
    let (mut stall, mut busy) = (None, busy::Watch::NONE);
    let start = 1_000;
    SINCE.store(0, Ordering::Relaxed);
    assert!(running(&mut stall, &mut busy, 0, span::read_at(start)).is_none());
    for n in 1..=9 {
        BUSY.fetch_add(second, Ordering::Relaxed);
        assert!(running(&mut stall, &mut busy, 0, span::read_at(start + n * second)).is_none(), "{n} s: not yet said");
    }
    SINCE.store(start + 9 * second, Ordering::Relaxed);
    assert!(running(&mut stall, &mut busy, 0, span::read_at(start + 9_995 * ms)).is_none(), "9.995 s: neither a stall nor said");
    assert!(stall.is_none());
    SINCE.store(0, Ordering::Relaxed);
    BUSY.fetch_add(1_010 * ms, Ordering::Relaxed);
    STALLS_ENDED.fetch_add(1, Ordering::Relaxed);
    assert!(running(&mut stall, &mut busy, 0, span::read_at(start + 10_020 * ms)).is_none(), "the stall's end drops the stretch");
    THRESHOLD.store(u64::MAX, Ordering::Relaxed);
}

/// Past its SAMPLES, a stall keeps its first ones and its latest last.
#[test]
fn a_long_stall_keeps_its_latest_sample_last() {
    let mut stall = Stall::default();
    for n in 0..SAMPLES + 5 {
        stall.commit(vec![format!("f{n}")], serde_json::json!({"at_ms": n}), None);
    }
    assert_eq!(stall.samples.len(), SAMPLES);
    assert_eq!(stall.samples[0], ["f0"]);
    assert_eq!(stall.samples[SAMPLES - 2], [format!("f{}", SAMPLES - 2)]);
    assert_eq!(stall.samples[SAMPLES - 1], [format!("f{}", SAMPLES + 4)]);
    assert_eq!(stall.sample_info.len(), SAMPLES);
    assert_eq!(stall.every(), LATEST);
}

/// A pass that takes input without waiting ends a span and counts; a
/// wait ends it and counts; the time worked holds the span running.
#[test]
fn passes_and_waits_end_spans_and_count() {
    let _guard = lock_tests();
    THRESHOLD.store(u64::MAX - 1, Ordering::Relaxed);
    let counted = || [&PASSES, &IDLE_ROUNDS, &WAITS].map(|count| count.load(Ordering::Relaxed));
    let before = counted();
    working();
    let span = SINCE.load(Ordering::Relaxed);
    assert_ne!(span, 0);
    assert_eq!(span::read().worked(span + 5), BUSY.load(Ordering::Relaxed) + 5, "the span running counts");
    input_taken();
    input_taken();
    idle_round();
    assert_ne!(SINCE.load(Ordering::Relaxed), span, "a pass ends a span");
    waiting();
    assert_eq!(SINCE.load(Ordering::Relaxed), 0);
    let after = counted();
    assert_eq!([after[0] - before[0], after[1] - before[1], after[2] - before[2]], [2, 1, 1]);
    THRESHOLD.store(u64::MAX, Ordering::Relaxed);
}

/// Raising an unanswered cooperative inspection leaves `cpu_last` intact;
/// only committing a sample advances the CPU baseline.
#[test]
fn cpu_last_advances_only_when_a_sample_is_committed() {
    let _guard = lock_tests();
    let base = Duration::from_millis(100);
    let mut stall = Stall { since: 1_000, cpu_last: Some(base), ..Stall::default() };
    // The evaluator runs Lisp, so an inspection is asked. The glance is
    // given: one read off this process would see the primitives other
    // tests run (`stall_sample::current_native`).
    stall.take(busy::Glance::Ask("lisp"), Some(Duration::from_millis(300)));
    assert!(stall.asked.is_some());
    assert!(stall.samples.is_empty());
    assert_eq!(stall.cpu_last, Some(base), "uncommitted tick must not advance cpu_last");
    stall.commit(vec!["fn".into()], serde_json::json!({"at_ms": 500, "in": "lisp"}), Some(Duration::from_millis(350)));
    assert_eq!(stall.cpu_last, Some(Duration::from_millis(350)));
    assert_eq!(stall.sample_info[0]["cpu_ms"], 250);
}

#[test]
fn keep_samples_until_the_evaluator_queues_the_ended_span() {
    let _guard = lock_tests();
    let since = 123;
    let mut stall = Some(Stall { since, samples: vec![vec!["work".into()]], ..Stall::default() });
    let mut busy = busy::Watch::NONE;
    SINCE.store(0, Ordering::Relaxed);
    assert!(running(&mut stall, &mut busy, 0, span::read_at(456)).is_none());
    ENDED.lock().unwrap().push_back(ended_at(since, 456, 0));
    let mut ready = take_ended(&mut stall, || None);
    assert!(stall.is_none());
    assert_eq!(ready.pop().unwrap().watched.unwrap().samples[0], ["work"]);
    let ended = ended_at(789, 900, 0);
    let line: serde_json::Value = serde_json::from_str(&record(&Stall::default(), 111, false, Some(&ended))).unwrap();
    assert_eq!(line["span"], 789);
    assert_eq!(line["sample_missing"], "no-watch-tick");
}
