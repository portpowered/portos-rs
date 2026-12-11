use super::instant as at;
use super::{Cron, CronError, Kind, Limits, Memory, Scope, Store, WakeId, entry};
use std::time::Duration;

const PRE_CLAIM_SNAPSHOT: &str = concat!(
    r#"{"version":1,"next_id":1,"entries":[{"id":"w_1","scope":"durable","kind":{"type":"at","#,
    r#""at":"1970-01-01T00:10:00Z"},"prompt":"Synthetic timer","speak":true,"#,
    r#""armed_at":"1970-01-01T00:00:00Z","armed_by":"runner","next_due":"1970-01-01T00:10:00Z","#,
    r#""fires":0,"revision":1}]}"#
);

fn saved(store: &Memory) -> String {
    let Ok(Some(bytes)) = store.read() else {
        unreachable!("the fixture store holds a snapshot")
    };
    String::from_utf8_lossy(&bytes).into_owned()
}

fn one_shot(store: &Memory) -> (Cron<&Memory>, WakeId) {
    let mut cron = Cron::load(store, Limits::default(), at(0)).0;
    let Ok(id) = cron.arm(entry(Kind::At(at(600)), Scope::Durable), at(0)) else {
        unreachable!("the fixture timer arms")
    };
    (cron, id)
}

#[test]
fn a_claim_stays_durable_until_delivered() {
    let store = Memory::default();
    let (mut cron, id) = one_shot(&store);
    assert!(cron.try_claim_due(at(599)).unwrap().0.is_none());
    store.refused.set(true);
    assert_eq!(cron.try_claim_due(at(600)).err(), Some(CronError::Store));
    assert_eq!(cron.next_due(), Some(at(600)));
    store.refused.set(false);
    let claimed = cron.try_claim_due(at(600)).unwrap().0.unwrap();
    assert_eq!((&claimed.due.id, claimed.due.at, claimed.attempt), (&id, at(600), 1));
    assert!(saved(&store).ends_with(r#""claim":{"attempt":1,"since":"1970-01-01T00:10:00Z"}}]}"#));
    assert_eq!(cron.next_due(), None);
    assert!(cron.take_due(at(700)).is_empty());
    assert!(cron.try_claim_due(at(700)).unwrap().0.is_none());
    assert_eq!(cron.settle_delivered(&id), Ok(true));
    assert_eq!(cron.settle_delivered(&id), Ok(false));
    assert!(cron.list().is_empty());
    assert_eq!(saved(&store), r#"{"version":1,"next_id":1,"entries":[]}"#);
}

#[test]
fn a_retried_claim_comes_back_under_the_same_id() {
    let store = Memory::default();
    let (mut cron, id) = one_shot(&store);
    cron.try_claim_due(at(600)).unwrap().0.unwrap();
    assert_eq!(cron.retry_claim(&id, at(660)), Ok(true));
    assert_eq!(cron.retry_claim(&id, at(660)), Ok(false));
    assert_eq!(cron.next_due(), Some(at(660)));
    assert!(cron.try_claim_due(at(659)).unwrap().0.is_none());
    let again = Cron::load(&store, Limits::default(), at(659)).0.try_claim_due(at(660));
    let claimed = again.unwrap().0.unwrap();
    assert_eq!((&claimed.due.id, claimed.due.at, claimed.attempt), (&id, at(660), 2));
    assert_eq!(cron.try_claim_due(at(660)).unwrap().0.unwrap().attempt, 2);
    assert_eq!(cron.settle_delivered(&id), Ok(true));
    assert_eq!(cron.next_due(), None);
}

#[test]
fn an_abandoned_claim_is_removed() {
    let store = Memory::default();
    let (mut cron, id) = one_shot(&store);
    assert_eq!(cron.abandon_claim(&id), Ok(false));
    cron.try_claim_due(at(600)).unwrap().0.unwrap();
    assert_eq!(cron.abandon_claim(&id), Ok(true));
    assert!(cron.list().is_empty());
    assert_eq!(Cron::load(&store, Limits::default(), at(600)).0.next_due(), None);
}

#[test]
fn a_claim_in_flight_at_restart_is_due_again_once() {
    for (restart, missed_seconds) in [(610, None), (900, Some(300))] {
        let store = Memory::default();
        let (mut cron, id) = one_shot(&store);
        cron.try_claim_due(at(600)).unwrap().0.unwrap();
        let (mut restarted, missed) = Cron::load(&store, Limits::default(), at(restart));
        assert_eq!(missed.first().map(|missed| missed.late_seconds), missed_seconds);
        let claimed = restarted.try_claim_due(at(restart)).unwrap().0;
        let claimed = claimed.map(|claimed| (claimed.due.id, claimed.due.fired_at, claimed.attempt));
        let expected = missed_seconds.is_none().then(|| (id.clone(), at(restart), 2));
        assert_eq!(claimed, expected);
        assert!(restarted.try_claim_due(at(restart + 1)).unwrap().0.is_none());
    }
}

#[test]
fn a_delivered_repeating_claim_advances_like_take_due() {
    let every = Kind::Every {
        period: Duration::from_secs(60),
        max_fires: None,
        until: None,
    };
    let (claiming, taking) = (Memory::default(), Memory::default());
    let mut take = Cron::load(&taking, Limits::default(), at(0)).0;
    take.arm(entry(every.clone(), Scope::Durable), at(0)).unwrap();
    assert_eq!(take.take_due(at(70)).len(), 1);
    let mut cron = Cron::load(&claiming, Limits::default(), at(0)).0;
    let id = cron.arm(entry(every, Scope::Durable), at(0)).unwrap();
    let claimed = cron.try_claim_due(at(70)).unwrap().0.unwrap();
    assert_eq!((claimed.due.at, cron.next_due()), (at(60), None));
    assert_eq!(cron.settle_delivered(&id), Ok(true));
    assert_eq!(cron.next_due(), Some(at(130)));
    assert_eq!(saved(&claiming), saved(&taking));
}

#[test]
fn a_pre_claim_snapshot_loads_and_round_trips() {
    let store = Memory::default();
    store.bytes.replace(Some(PRE_CLAIM_SNAPSHOT.as_bytes().to_vec()));
    let mut cron = Cron::load(&store, Limits::default(), at(0)).0;
    assert_eq!(cron.check_loaded(), Ok(()));
    let id = cron.try_claim_due(at(600)).unwrap().0.unwrap().due.id;
    assert_eq!(cron.retry_claim(&id, at(600)), Ok(true));
    let retried = saved(&store);
    assert!(
        retried.ends_with(r#""revision":1,"claim":{"attempt":2}}]}"#),
        "{retried}"
    );
    assert_eq!(Cron::load(&store, Limits::default(), at(0)).0.check_loaded(), Ok(()));
    let unclaimed = Memory::default();
    let (_, id) = one_shot(&unclaimed);
    assert_eq!(
        (saved(&unclaimed).as_str(), id),
        (PRE_CLAIM_SNAPSHOT, WakeId("w_1".into()))
    );
}
