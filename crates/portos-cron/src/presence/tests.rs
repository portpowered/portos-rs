use super::{Presence, PresenceState::*};
use std::time::Duration;

const ZERO: Duration = Duration::ZERO;

fn seconds(value: u64) -> Duration {
    Duration::from_secs(value)
}

#[test]
fn present_fires_at_once_when_seen() {
    let mut presence = Presence::default();
    presence.sample(ZERO, true, None);
    assert!(presence.check(Present, ZERO, ZERO).is_none());
    presence.sample(seconds(1), true, None);
    assert_eq!(presence.check(Present, seconds(1), ZERO).unwrap().absent_seconds, 0);
}

#[test]
fn arrived_needs_absence_first() {
    let mut presence = Presence::default();
    for time in [0, 1] {
        presence.sample(seconds(time), true, None);
    }
    assert!(presence.check(Arrived, ZERO, seconds(30)).is_none());
    for time in 2..32 {
        presence.sample(seconds(time), false, None);
    }
    presence.sample(seconds(31), true, None);
    assert!(presence.check(Arrived, ZERO, seconds(30)).is_none());
    presence.sample(seconds(32), true, None);
    assert_eq!(presence.check(Arrived, ZERO, seconds(30)).unwrap().absent_seconds, 30);
    assert!(presence.check(Arrived, seconds(2), seconds(30)).is_none());
}

#[test]
fn left_after_min_absent() {
    let mut presence = Presence::default();
    for time in [0, 9, 10, 29] {
        presence.sample(seconds(time), false, None);
        assert!(presence.check(Left, ZERO, seconds(30)).is_none());
        assert_eq!(presence.check(Left, ZERO, ZERO).is_some(), time >= 10);
    }
    presence.sample(seconds(30), false, None);
    assert_eq!(presence.check(Left, ZERO, seconds(30)).unwrap().absent_seconds, 30);
}

#[test]
fn looking_needs_engaged_for_1s() {
    let mut presence = Presence::default();
    for millis in [0, 100, 1000] {
        presence.sample(Duration::from_millis(millis), true, Some(true));
    }
    assert!(presence.check(Looking, ZERO, ZERO).is_none());
    presence.sample(Duration::from_millis(1100), true, Some(true));
    assert_eq!(presence.check(Looking, ZERO, ZERO).unwrap().absent_seconds, 0);
}

#[test]
fn one_noisy_sample_ignored() {
    let mut presence = Presence::default();
    for (time, seen) in [(0, true), (1, false), (2, true)] {
        presence.sample(seconds(time), seen, None);
    }
    assert_eq!(presence.check(Present, ZERO, ZERO).unwrap().absent_seconds, 0);
    presence.sample(seconds(3), true, None);
    presence.sample(seconds(4), false, None);
    assert_eq!(presence.check(Present, ZERO, ZERO).unwrap().absent_seconds, 0);
}
