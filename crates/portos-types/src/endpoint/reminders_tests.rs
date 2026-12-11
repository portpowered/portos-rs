use super::*;
use crate::endpoint::{CAPABILITY_PREFIX, REMINDERS_PROVIDER};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{from_value, json, to_value};

fn round_trip<T: DeserializeOwned + Serialize>(body: &Value) -> serde_json::Result<T> {
    let decoded = T::deserialize(body)?;
    assert_eq!(&to_value(&decoded)?, body);
    Ok(decoded)
}

const DUE_DATE: &str = "2027-01-16T07:00:00.123-08:00";

fn reminder() -> Value {
    json!({
        "reminderId":"reminder-1","listId":"list-1","title":"Water plants","notes":"Use the small can",
        "completed":false,"revision":"rev-1","dueDate":DUE_DATE,
        "timeZone":"America/Los_Angeles","allDay":false,
    })
}

#[test]
fn create_round_trips() -> serde_json::Result<()> {
    let create = round_trip::<CreateReminder>(&json!({
        "listId":"list-1","title":"Water plants","notes":"Use the small can",
        "dueDate":DUE_DATE,"timeZone":"America/Los_Angeles","allDay":false,
    }))?;
    assert_eq!(create.due_date.as_deref(), Some(DUE_DATE));
    let response = round_trip::<CreateReminderResponse>(&json!({"reminder":reminder()}))?;
    assert_eq!(response.reminder.revision.as_deref(), Some("rev-1"));
    Ok(())
}

#[test]
fn list_round_trips() -> serde_json::Result<()> {
    let list = round_trip::<ListReminders>(&json!({
        "listId":"list-1","includeCompleted":true,"cursor":"first-page","maxResults":7,
    }))?;
    assert!(list.includes_completed());
    let response = round_trip::<ListRemindersResponse>(&json!({
        "reminderLists":[{"listId":"list-1","title":"Home","providerField":7}],
        "reminders":[reminder()],"nextCursor":"next-page",
    }))?;
    assert_eq!(response.next_cursor.as_deref(), Some("next-page"));
    assert_eq!(response.reminder_lists[0].extra["providerField"], 7);
    Ok(())
}

#[test]
fn update_round_trips() -> serde_json::Result<()> {
    let update = round_trip::<UpdateReminder>(&json!({
        "reminderId":"reminder-1","revision":"rev-1","title":"Water plants","notes":"",
        "completed":true,"clearDueDate":true,
    }))?;
    assert_eq!(update.revision, "rev-1");
    let mut updated = reminder();
    updated["completed"] = json!(true);
    updated["revision"] = json!("rev-2");
    let response = round_trip::<UpdateReminderResponse>(&json!({"reminder":updated}))?;
    assert_eq!(response.reminder.revision.as_deref(), Some("rev-2"));
    Ok(())
}

#[test]
fn delete_round_trips() -> serde_json::Result<()> {
    let delete = round_trip::<DeleteReminder>(&json!({"reminderId":"reminder-1","revision":"rev-2"}))?;
    assert_eq!(delete.reminder_id, "reminder-1");
    round_trip::<DeleteReminderResponse>(&json!({}))?;
    Ok(())
}

#[test]
fn message_names_are_the_canonical_ones() {
    assert_eq!(
        format!("{CAPABILITY_PREFIX}{REMINDERS_PROVIDER}"),
        "port1/systems/zero/capability-interfaces/reminders-provider"
    );
    for (actual, expected) in [
        (CREATE_REMINDER, "create-reminder"),
        (CREATE_REMINDER_RESPONSE, "create-reminder-response"),
        (LIST_REMINDERS, "list-reminders"),
        (LIST_REMINDERS_RESPONSE, "list-reminders-response"),
        (UPDATE_REMINDER, "update-reminder"),
        (UPDATE_REMINDER_RESPONSE, "update-reminder-response"),
        (DELETE_REMINDER, "delete-reminder"),
        (DELETE_REMINDER_RESPONSE, "delete-reminder-response"),
    ] {
        assert_eq!(actual, expected);
    }
    assert_eq!(STALE_REVISION, "STALE_REVISION");
    assert_ne!(STALE_REVISION_MESSAGE, "");
}

#[test]
fn replies_serialize_as_their_payload_by_kind() -> serde_json::Result<()> {
    let reminder: Reminder = from_value(reminder())?;
    let replies = [
        (
            Reply::List(ListRemindersResponse {
                reminder_lists: vec![],
                reminders: vec![],
                next_cursor: None,
            }),
            json!({"list":{"reminderLists":[],"reminders":[]}}),
        ),
        (
            Reply::Created(CreateReminderResponse {
                reminder: reminder.clone(),
            }),
            json!({"created":{"reminder":self::reminder()}}),
        ),
        (
            Reply::Updated(UpdateReminderResponse { reminder }),
            json!({"updated":{"reminder":self::reminder()}}),
        ),
        (Reply::Deleted(DeleteReminderResponse {}), json!({"deleted":{}})),
    ];
    for (reply, expected) in replies {
        assert_eq!(to_value(&reply)?, expected);
    }
    Ok(())
}

#[test]
fn list_omission_and_page_limits_are_preserved() -> serde_json::Result<()> {
    let all_lists = round_trip::<ListReminders>(&json!({}))?;
    assert_eq!(all_lists.list_id, None);
    assert!(!all_lists.includes_completed());
    for limit in [1, 1000] {
        let list = round_trip::<ListReminders>(&json!({"maxResults":limit,"includeCompleted":false}))?;
        assert_eq!(list.max_results, Some(limit));
        assert!(!list.includes_completed());
    }
    Ok(())
}

#[test]
fn schema_invalid_payloads_are_refused() {
    assert!(from_value::<DeleteReminder>(json!({"reminderId":"reminder-1"})).is_err());
    assert!(from_value::<DeleteReminder>(json!({"reminderId":"reminder-1","revision":""})).is_err());
    for max in [0, 1001] {
        assert!(from_value::<ListReminders>(json!({"maxResults":max})).is_err());
    }
    assert!(from_value::<ListReminders>(json!({"listId":""})).is_err());
    assert!(from_value::<ListReminders>(json!({"cursor":null})).is_err());
    assert!(from_value::<ListReminders>(json!({"extra":true})).is_err());
    assert!(from_value::<CreateReminder>(json!({"listId":"list-1","title":""})).is_err());
    assert!(from_value::<UpdateReminder>(json!({"reminderId":"reminder-1","revision":"1","title":""})).is_err());
    assert!(from_value::<CreateReminderResponse>(json!({})).is_err());
    assert!(from_value::<ListRemindersResponse>(json!({"reminderLists":[]})).is_err());
    for body in [json!([]), Value::Null, json!({"deleted":true})] {
        assert!(from_value::<DeleteReminderResponse>(body).is_err());
    }
}
