use jiff::{Timestamp, Zoned, tz::TimeZone};
use portos_cron::{Cron, CronError, CronExpr, Entry, EntryEdit, Kind, Limits, Scope, Store, StoreError, WakeId};
use std::{
    cell::{Cell, RefCell},
    time::Duration,
};

#[path = "cron/claims.rs"]
mod claims;
#[path = "cron/reminders.rs"]
mod reminders;

#[derive(Default)]
struct Memory {
    bytes: RefCell<Option<Vec<u8>>>,
    refused: Cell<bool>,
}

impl Store for &Memory {
    fn read(&self) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(self.bytes.borrow().clone())
    }

    fn write(&self, bytes: &[u8]) -> Result<(), StoreError> {
        if self.refused.get() {
            return Err(StoreError);
        }
        self.bytes.replace(Some(bytes.to_vec()));
        Ok(())
    }
}

fn entry(kind: Kind, scope: Scope) -> Entry {
    Entry {
        kind,
        scope,
        prompt: "Synthetic timer".into(),
        params: None,
        label: None,
    }
}

fn instant(seconds: i64) -> Timestamp {
    let Ok(timestamp) = Timestamp::from_second(seconds) else {
        unreachable!("invalid fixture timestamp at Unix second {seconds}")
    };
    timestamp
}

#[test]
fn in_seconds_fires_once_at_due() {
    let store = Memory::default();
    let mut cron = Cron::load(&store, Limits::default(), instant(0)).0;
    let id = cron
        .arm(entry(Kind::At(instant(600)), Scope::Durable), instant(0))
        .unwrap();
    assert_eq!(id, WakeId("w_1".into()));
    assert_eq!(cron.next_due(), Some(instant(600)));
    assert_eq!(cron.take_due(instant(599)).len(), 0);
    let due = cron.take_due(instant(600));
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].id, id);
    assert_eq!(due[0].prompt, "Synthetic timer");
    assert_eq!(due[0].at, instant(600));
    assert_eq!(cron.take_due(instant(601)).len(), 0);
    assert_eq!(cron.next_due(), None);
}

#[test]
fn period_below_5s_refused() {
    let store = Memory::default();
    let mut cron = Cron::load(&store, Limits::default(), instant(0)).0;
    let repeating = |period| {
        entry(
            Kind::Every {
                period: Duration::from_secs(period),
                max_fires: None,
                until: None,
            },
            Scope::Session,
        )
    };
    assert_eq!(cron.arm(repeating(4), instant(0)), Err(CronError::PeriodTooShort));
    assert_eq!(cron.next_due(), None);
    assert_eq!(cron.arm(repeating(5), instant(0)), Ok(WakeId("w_1".into())));
    assert_eq!(cron.next_due(), Some(instant(5)));
}

#[test]
fn loop_ticks_every_period() {
    let store = Memory::default();
    let mut cron = Cron::load(&store, Limits::default(), instant(0)).0;
    let repeating = Kind::Every {
        period: Duration::from_secs(5),
        max_fires: Some(6),
        until: None,
    };
    let id = cron.arm(entry(repeating, Scope::Session), instant(0)).unwrap();
    for tick in 1..=4 {
        let deadline = instant(i64::from(tick) * 5);
        assert!(cron.take_due(instant(i64::from(tick) * 5 - 1)).is_empty());
        let due = cron.take_due(deadline);
        assert_eq!(due.len(), 1, "occurrences at tick {tick}");
        let due = &due[0];
        assert_eq!(
            (due.at, &due.id, due.loop_id.as_ref(), due.tick, due.last_tick),
            (deadline, &id, Some(&id), Some(tick), false)
        );
    }
    let due = cron.take_due(instant(33));
    assert_eq!(due.len(), 1, "delayed poll should coalesce to the last occurrence");
    let due = &due[0];
    assert_eq!((due.at, due.tick, due.last_tick), (instant(30), Some(6), true));
    assert!(cron.take_due(instant(40)).is_empty());
    assert!(store.bytes.borrow().is_none());
}

fn capped(scope: Scope, limit: u32) {
    let store = Memory::default();
    let mut cron = Cron::load(&store, Limits::default(), instant(0)).0;
    for index in 1..=limit {
        assert_eq!(
            cron.arm(entry(Kind::At(instant(90)), scope), instant(0)),
            Ok(WakeId(format!("w_{index}")))
        );
    }
    assert_eq!(
        cron.arm(entry(Kind::At(instant(60)), scope), instant(0)),
        Err(CronError::TooMany)
    );
    assert_eq!(cron.next_due(), Some(instant(90)));
    assert_eq!(cron.take_due(instant(90)).len(), limit as usize);
}

#[test]
fn thirty_third_durable_refused() {
    capped(Scope::Durable, 32);
}

#[test]
fn ninth_session_refused() {
    capped(Scope::Session, 8);
}

#[test]
fn cancel_session_keeps_durable() {
    let store = Memory::default();
    let mut cron = Cron::load(&store, Limits::default(), instant(0)).0;
    let durable = cron
        .arm(entry(Kind::At(instant(8)), Scope::Durable), instant(0))
        .unwrap();
    cron.arm(entry(Kind::At(instant(1)), Scope::Session), instant(0))
        .unwrap();
    let before = (&store).read().unwrap();
    assert_eq!(cron.cancel_session(), 1);
    assert_eq!((&store).read().unwrap(), before);
    assert_eq!(cron.next_due(), Some(instant(8)));
    assert_eq!(cron.take_due(instant(8))[0].id, durable);
}

#[test]
fn failed_write_preserves_accepted_arm_and_sequence() {
    let store = Memory::default();
    let mut cron = Cron::load(&store, Limits::default(), instant(0)).0;
    assert_eq!(
        cron.arm(entry(Kind::At(instant(7)), Scope::Durable), instant(0)),
        Ok(WakeId("w_1".into()))
    );
    let before = (&store).read().unwrap();
    store.refused.set(true);
    assert_eq!(
        cron.arm(entry(Kind::At(instant(2)), Scope::Durable), instant(0)),
        Err(CronError::Store)
    );
    assert!(cron.take_due(instant(7)).is_empty());
    assert_eq!(cron.next_due(), Some(instant(7)));
    assert_eq!((&store).read().unwrap(), before);
    store.refused.set(false);
    assert_eq!(
        cron.arm(entry(Kind::At(instant(2)), Scope::Durable), instant(0)),
        Ok(WakeId("w_2".into()))
    );
}

#[test]
fn restart_reloads_durable_drops_session() {
    let memory = Memory::default();
    let store = || &memory;
    let mut cron = Cron::load(store(), Limits::default(), instant(0)).0;
    let id = cron
        .arm(entry(Kind::At(instant(600)), Scope::Durable), instant(0))
        .unwrap();
    cron.arm(entry(Kind::At(instant(300)), Scope::Session), instant(0))
        .unwrap();
    drop(cron);

    let mut restarted = Cron::load(store(), Limits::default(), instant(0)).0;
    assert_eq!(restarted.next_due(), Some(instant(600)));
    assert_eq!(restarted.take_due(instant(599)).len(), 0);
    let due = restarted.take_due(instant(600));
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].id, id);
    assert_eq!(due[0].prompt, "Synthetic timer");
    assert_eq!(Cron::load(store(), Limits::default(), instant(0)).0.next_due(), None);
}

#[test]
fn missed_under_grace_fires_once() {
    let store = Memory::default();
    let mut cron = Cron::load(&store, Limits::default(), instant(0)).0;
    let id = cron
        .arm(entry(Kind::At(instant(600)), Scope::Durable), instant(0))
        .unwrap();
    let (mut restarted, missed) = Cron::load(&store, Limits::default(), instant(899));
    let due = restarted.take_due(instant(899));
    assert_eq!((due.len(), missed.len()), (1, 0));
    assert_eq!(
        (due[0].id.clone(), due[0].at, due[0].fired_at),
        (id, instant(600), instant(899))
    );
    assert_eq!(restarted.take_due(instant(900)).len(), 0);
}

#[test]
fn missed_over_grace_reported() {
    for late_seconds in [300, 301] {
        let store = Memory::default();
        let mut cron = Cron::load(&store, Limits::default(), instant(0)).0;
        let id = cron
            .arm(entry(Kind::At(instant(600)), Scope::Durable), instant(0))
            .unwrap();
        let time = instant(600 + late_seconds);
        let (mut restarted, missed) = Cron::load(&store, Limits::default(), time);
        let due = restarted.take_due(time);
        assert_eq!((due.len(), missed.len()), (0, 1));
        assert_eq!(
            (&missed[0].id, missed[0].kind, missed[0].late_seconds),
            (&id, "timer", late_seconds.unsigned_abs())
        );
        let (reloaded, missed) = Cron::load(&store, Limits::default(), time);
        assert_eq!((reloaded.next_due(), missed.len()), (None, 0));
    }
}

#[test]
fn failed_restart_write_retries_with_the_original_grace_cutoff() {
    let store = Memory::default();
    let (mut cron, _) = Cron::load(&store, Limits::default(), instant(0));
    let id = cron
        .arm(entry(Kind::At(instant(600)), Scope::Durable), instant(0))
        .unwrap();
    store.refused.set(true);
    let (mut restarted, missed) = Cron::load(&store, Limits::default(), instant(899));
    assert!(missed.is_empty());
    assert_eq!(restarted.try_take_due(instant(900)).err(), Some(CronError::Store));
    assert_eq!(restarted.next_due(), Some(instant(600)));
    store.refused.set(false);
    let (due, missed) = restarted.try_take_due(instant(901)).unwrap();
    assert_eq!((due.len(), missed.len()), (1, 0));
    assert_eq!((&due[0].id, due[0].fired_at), (&id, instant(899)));
    assert_eq!(restarted.next_due(), None);
}

#[test]
fn the_snapshot_bytes_are_the_v1_format() {
    let store = Memory::default();
    let mut cron = Cron::load(&store, Limits::default(), instant(0)).0;
    cron.arm(entry(Kind::At(instant(600)), Scope::Durable), instant(0))
        .unwrap();
    cron.arm(entry(Kind::At(instant(300)), Scope::Session), instant(0))
        .unwrap();
    let bytes = (&store).read().unwrap().unwrap();
    assert_eq!(
        String::from_utf8(bytes).unwrap(),
        concat!(
            r#"{"version":1,"next_id":1,"entries":[{"id":"w_1","scope":"durable","kind":{"type":"at","#,
            r#""at":"1970-01-01T00:10:00Z"},"prompt":"Synthetic timer","speak":true,"#,
            r#""armed_at":"1970-01-01T00:00:00Z","armed_by":"runner","next_due":"1970-01-01T00:10:00Z","#,
            r#""fires":0,"revision":1}]}"#
        )
    );
}

#[test]
fn a_snapshot_without_sequence_or_revisions_still_loads() {
    let store = Memory::default();
    store.bytes.replace(Some(
        concat!(
            r#"{"version":1,"entries":[{"id":"w_4","scope":"durable","kind":{"type":"at","#,
            r#""at":"1970-01-01T00:10:00Z"},"prompt":"Synthetic timer","speak":true,"#,
            r#""armed_at":"1970-01-01T00:00:00Z","armed_by":"voice","next_due":"1970-01-01T00:10:00Z","#,
            r#""fires":0}]}"#
        )
        .as_bytes()
        .to_vec(),
    ));
    let mut cron = Cron::load(&store, Limits::default(), instant(0)).0;
    assert_eq!(cron.check_loaded(), Ok(()));
    let listed = cron.list();
    assert_eq!(
        (&listed[0].id, listed[0].revision, listed[0].armed_by.name()),
        (&WakeId("w_4".into()), 1, "voice")
    );
    assert_eq!(
        cron.arm(entry(Kind::At(instant(900)), Scope::Durable), instant(0)),
        Ok(WakeId("w_5".into()))
    );
}

fn next(expr: &str, from: &str) -> String {
    let Ok(schedule) = CronExpr::parse(expr) else {
        unreachable!("invalid fixture cron expression: {expr}")
    };
    let Ok(start) = from.parse::<Zoned>() else {
        unreachable!("invalid fixture zoned timestamp: {from}")
    };
    let Some(next) = schedule.next_after(start) else {
        unreachable!("no occurrence for fixture cron expression {expr} after {from}")
    };
    next.to_string()
}

#[test]
fn cron_every_weekday_7am_london() {
    assert_eq!(
        next("0 7 * * 1-5", "2026-03-06T08:00:00+00:00[Europe/London]"), // lint-rules: allow-literal synthetic time fixture
        "2026-03-09T07:00:00+00:00[Europe/London]" // lint-rules: allow-literal synthetic time fixture
    );
}

#[test]
fn cron_dst_gap_skips_to_next_valid() {
    let midnight = "2026-03-08T00:00:00-05:00[America/New_York]";
    for (expr, start, expected) in [
        ("30 1 * * *", midnight, "2026-03-08T01:30:00-05:00[America/New_York]"),
        (
            "30 1 * * *",
            "2026-03-08T01:31:00-05:00[America/New_York]",
            "2026-03-09T01:30:00-04:00[America/New_York]",
        ),
        ("30 2 * * *", midnight, "2026-03-09T02:30:00-04:00[America/New_York]"),
    ] {
        assert_eq!(next(expr, start), expected);
    }
}

#[test]
fn cron_dst_repeat_fires_once() {
    let zone = TimeZone::get("America/New_York").unwrap();
    let store = Memory::default();
    let mut cron = Cron::load(&store, Limits::default(), instant(0)).0;
    let kind = Kind::Cron {
        expr: CronExpr::parse("30 1 * * *").unwrap(),
        tz: zone,
        max_fires: None,
        until: None,
    };
    let at = |time: &str| time.parse::<Timestamp>().unwrap();
    let early = at("2026-11-01T05:30:00Z");
    let late = at("2026-11-01T06:30:00Z");
    let id = cron
        .arm(entry(kind, Scope::Durable), at("2026-11-01T04:00:00Z"))
        .unwrap();
    assert_eq!(cron.next_due(), Some(early));
    let due = cron.take_due(early);
    assert_eq!(due.len(), 1);
    assert_eq!((due[0].id.clone(), due[0].at), (id, early));
    assert!(cron.take_due(late).is_empty());
    assert_eq!(cron.next_due(), Some(at("2026-11-02T06:30:00Z")));
}

#[test]
fn cron_expr_rejects() {
    for bad in ["0 0 0 * * *", "61 * * * *", "*/0 * * * *", "0 0 * * 6-2", "0 0 * * 1,"] {
        assert!(matches!(CronExpr::parse(bad), Err(CronError::BadExpr(_))), "{bad}");
    }
    assert_eq!(
        next(
            "10,30-40/5 8 * JAN,MAR MON-FRI",
            "2026-03-06T08:30:01+00:00[Europe/London]" // lint-rules: allow-literal synthetic time fixture
        ),
        "2026-03-06T08:35:00+00:00[Europe/London]" // lint-rules: allow-literal synthetic time fixture
    );
}

#[test]
fn recurring_schedule_respects_bounds_without_replaying_missed_matches() {
    for (max_fires, until) in [(Some(2), None), (None, Some(instant(240)))] {
        let store = Memory::default();
        let mut cron = Cron::load(&store, Limits::default(), instant(0)).0;
        let kind = Kind::Cron {
            expr: CronExpr::parse("* * * * *").unwrap(),
            tz: TimeZone::UTC,
            max_fires,
            until,
        };
        let id = cron.arm(entry(kind, Scope::Durable), instant(0)).unwrap();
        let due = cron.take_due(instant(195));
        assert_eq!(due.len(), 1);
        assert_eq!((&due[0].id, due[0].at), (&id, instant(60)));
        assert_eq!(cron.next_due(), Some(instant(240)));
        drop(cron);
        let mut cron = Cron::load(&store, Limits::default(), instant(0)).0;
        assert_eq!(cron.next_due(), Some(instant(240)));
        assert_eq!(cron.take_due(instant(240)).len(), 1);
        assert_eq!(cron.next_due(), None);
        assert!(cron.take_due(instant(300)).is_empty());
    }
}

#[test]
fn failed_edit_and_cancel_keep_the_last_good_entry() {
    let store = Memory::default();
    let mut cron = Cron::load(&store, Limits::default(), instant(0)).0;
    let id = cron
        .arm(entry(Kind::At(instant(60)), Scope::Durable), instant(0))
        .unwrap();
    let before = (&store).read().unwrap();
    store.refused.set(true);
    let edit = EntryEdit {
        prompt: Some("Uncommitted prompt".into()),
        label: None,
        params: None,
    };
    assert_eq!(cron.update(&id, edit), Err(CronError::Store));
    assert!(!cron.cancel(&id));
    assert_eq!(cron.try_cancel(&id, None), Err(CronError::Store));
    assert_eq!((&store).read().unwrap(), before);
    assert_eq!(cron.next_due(), Some(instant(60)));
    store.refused.set(false);
    assert_eq!(cron.take_due(instant(60))[0].prompt, "Synthetic timer");
}
