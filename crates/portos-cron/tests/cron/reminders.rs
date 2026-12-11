use super::instant as at;
use super::{Cron, CronError, Entry, Kind, Limits, Memory, Scope, Store, Timestamp, WakeId};

fn entry(due: Timestamp) -> Entry {
    Entry {
        kind: Kind::At(due),
        scope: Scope::Durable,
        prompt: "Synthetic timer marker.".into(),
        params: None,
        label: Some("Tea timer".into()),
    }
}

#[test]
fn reschedule_is_atomic_and_revision_checked() {
    let store = Memory::default();
    let mut cron = Cron::load(&store, Limits::default(), at(0)).0;
    let id = cron.arm(entry(at(600)), at(0)).unwrap();
    let seen_by_a = cron.list()[0].revision;
    let seen_by_b = cron.list()[0].revision;
    assert_eq!((seen_by_a, seen_by_b), (1, 1));

    store.refused.set(true);
    let initial = (&store).read().unwrap();
    assert_eq!(
        cron.reschedule(&id, 1, Some(at(900)), Some("Committed edit".into()))
            .err(),
        Some(CronError::Store)
    );
    assert_eq!(cron.next_due(), Some(at(600)));
    assert_eq!(cron.list()[0].revision, 1);
    assert_eq!(cron.list()[0].prompt, "Synthetic timer marker.");
    assert_eq!((&store).read().unwrap(), initial);

    store.refused.set(false);
    let winner = cron
        .reschedule(&id, seen_by_a, Some(at(900)), Some("Committed edit".into()))
        .unwrap();
    assert_eq!(
        (winner.id, winner.revision, winner.next, winner.prompt.as_str()),
        (id.clone(), 2, at(900), "Committed edit")
    );
    let committed = (&store).read().unwrap();
    assert_eq!(
        cron.reschedule(&id, seen_by_b, Some(at(10)), Some("Stale edit".into()))
            .err(),
        Some(CronError::Stale)
    );
    assert_eq!(cron.try_cancel(&id, Some(seen_by_b)), Err(CronError::Stale));
    assert_eq!(cron.next_due(), Some(at(900)));
    assert_eq!((&store).read().unwrap(), committed);

    store.refused.set(true);
    assert_eq!(cron.try_cancel(&id, Some(2)), Err(CronError::Store));
    assert_eq!(cron.next_due(), Some(at(900)));
    assert_eq!((&store).read().unwrap(), committed);
}

#[test]
fn older_store_file_loads_with_revision_1() {
    let store = Memory::default();
    (&store)
        .write(
            br#"{"version":1,"entries":[{"id":"w_8","scope":"durable",
        "kind":{"type":"at","at":"1970-01-01T00:10:00Z"},"prompt":"Legacy synthetic marker",
        "label":"Tea timer","speak":true,"armed_at":"1970-01-01T00:00:00Z","armed_by":"runner",
        "next_due":"1970-01-01T00:10:00Z","fires":0}]}"#,
        )
        .unwrap();
    let mut cron = Cron::load(&store, Limits::default(), at(0)).0;
    let listed = cron.list();
    assert_eq!(listed.len(), 1);
    let old = &listed[0];
    assert_eq!(old.id.0, "w_8");
    assert!(old.scope == Scope::Durable);
    assert_eq!(old.label.as_deref(), Some("Tea timer"));
    assert_eq!(old.prompt, "Legacy synthetic marker");
    assert_eq!(old.next, at(600));
    assert_eq!(old.revision, 1);

    assert_eq!(cron.try_cancel(&old.id, Some(1)), Ok(true));
    let mut reopened = Cron::load(&store, Limits::default(), at(0)).0;
    assert_eq!(reopened.list().len(), 0);
    assert_eq!(reopened.arm(entry(at(600)), at(0)), Ok(WakeId("w_9".into())));
}

#[test]
fn edited_timer_due_at_its_arming_instant_survives_reopen() {
    let store = Memory::default();
    let mut cron = Cron::load(&store, Limits::default(), at(0)).0;
    let id = cron.arm(entry(at(600)), at(0)).unwrap();
    assert_eq!(cron.reschedule(&id, 1, Some(at(0)), None).unwrap().next, at(0));

    let mut reopened = Cron::load(&store, Limits::default(), at(0)).0;
    assert_eq!(reopened.list()[0].revision, 2);
    let delivery = reopened.take_due(at(0));
    assert_eq!(delivery.len(), 1);
    assert_eq!(delivery[0].id, id);
    assert_eq!(delivery[0].at, at(0));
    assert_eq!(reopened.take_due(at(600)).len(), 0);
}
