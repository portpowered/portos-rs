//! The four reminders-provider 1.0 message pairs from the Port OS schema
//! (interface [`super::REMINDERS_PROVIDER`]). Due instants and provider
//! revisions are carried verbatim.
//!
//! Ported from Echo's `echo-contracts` `endpoint::reminders` (portos-echo
//! 79be5676), wire unchanged.

use serde::{Deserialize, Deserializer, Serialize, de::Error as _};
use serde_json::{Map, Value};

/// The refusal code of an update or delete whose `revision` is no longer the
/// reminder's current one. How a provider maps it to a dispatch error, and
/// the text it sends, is the provider's own.
pub const STALE_REVISION: &str = "STALE_REVISION";
/// A neutral message for [`STALE_REVISION`], for a provider without its own.
pub const STALE_REVISION_MESSAGE: &str = "The reminder has changed since it was read; read it again and retry.";

pub const CREATE_REMINDER: &str = "create-reminder";
pub const CREATE_REMINDER_RESPONSE: &str = "create-reminder-response";
pub const LIST_REMINDERS: &str = "list-reminders";
pub const LIST_REMINDERS_RESPONSE: &str = "list-reminders-response";
pub const UPDATE_REMINDER: &str = "update-reminder";
pub const UPDATE_REMINDER_RESPONSE: &str = "update-reminder-response";
pub const DELETE_REMINDER: &str = "delete-reminder";
pub const DELETE_REMINDER_RESPONSE: &str = "delete-reminder-response";

/// One provider's success answer: the payload of the `-response` to the
/// message it answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Reply {
    List(ListRemindersResponse),
    Created(CreateReminderResponse),
    Updated(UpdateReminderResponse),
    Deleted(DeleteReminderResponse),
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateReminder {
    #[serde(deserialize_with = "nonempty")]
    pub list_id: String,
    #[serde(deserialize_with = "nonempty")]
    pub title: String,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub due_date: Option<String>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub all_day: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CreateReminderResponse {
    pub reminder: Reminder,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListReminders {
    #[serde(
        default,
        deserialize_with = "present_nonempty",
        skip_serializing_if = "Option::is_none"
    )]
    pub list_id: Option<String>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub include_completed: Option<bool>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(default, deserialize_with = "page_size", skip_serializing_if = "Option::is_none")]
    pub max_results: Option<u16>,
}

impl ListReminders {
    /// Whether completed entries were requested. Omission defaults to false.
    #[must_use]
    pub fn includes_completed(&self) -> bool {
        self.include_completed.unwrap_or(false)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListRemindersResponse {
    pub reminder_lists: Vec<ReminderList>,
    pub reminders: Vec<Reminder>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateReminder {
    #[serde(deserialize_with = "nonempty")]
    pub reminder_id: String,
    #[serde(deserialize_with = "nonempty")]
    pub revision: String,
    #[serde(
        default,
        deserialize_with = "present_nonempty",
        skip_serializing_if = "Option::is_none"
    )]
    pub title: Option<String>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub completed: Option<bool>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub due_date: Option<String>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub all_day: Option<bool>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub clear_due_date: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateReminderResponse {
    pub reminder: Reminder,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeleteReminder {
    #[serde(deserialize_with = "nonempty")]
    pub reminder_id: String,
    #[serde(deserialize_with = "nonempty")]
    pub revision: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "Map<String, Value>")]
pub struct DeleteReminderResponse {}

impl TryFrom<Map<String, Value>> for DeleteReminderResponse {
    type Error = &'static str;

    fn try_from(fields: Map<String, Value>) -> Result<Self, Self::Error> {
        if fields.is_empty() {
            Ok(Self {})
        } else {
            Err("delete-reminder-response must be an empty object")
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Reminder {
    pub reminder_id: String,
    pub list_id: String,
    pub title: String,
    pub completed: bool,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub due_date: Option<String>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub all_day: Option<bool>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReminderList {
    pub list_id: String,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The shared `ReminderList` schema also allows provider-specific fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(data: D) -> Result<Option<T>, D::Error> {
    T::deserialize(data).map(Some)
}

fn nonempty<'de, D: Deserializer<'de>>(data: D) -> Result<String, D::Error> {
    let value = String::deserialize(data)?;
    if value.is_empty() {
        return Err(D::Error::custom("expected a nonempty string"));
    }
    Ok(value)
}

fn present_nonempty<'de, D: Deserializer<'de>>(data: D) -> Result<Option<String>, D::Error> {
    nonempty(data).map(Some)
}

fn page_size<'de, D: Deserializer<'de>>(data: D) -> Result<Option<u16>, D::Error> {
    let size = u16::deserialize(data)?;
    if !(1..=1000).contains(&size) {
        return Err(D::Error::custom("maxResults must be 1 to 1000"));
    }
    Ok(Some(size))
}

#[cfg(test)]
#[path = "reminders_tests.rs"]
mod tests;
