//! Capability messages and attribute descriptors, built by `crate::capabilities`.
use serde::{Serialize, de::DeserializeOwned};
use std::{borrow::Cow, fmt, marker::PhantomData};

/// One capability message: header namespace, name and version, and a typed body.
///
/// Serializes to the wire envelope `{"header":{"namespace","name","version"},"body":..}`
/// that `sendMessage` takes as `message`.
#[derive(Clone, Debug, PartialEq)]
pub struct CapabilityMessage<P> {
    namespace: Cow<'static, str>,
    name: Cow<'static, str>,
    version: Cow<'static, str>,
    /// The message body.
    pub payload: P,
}

impl<P> CapabilityMessage<P> {
    pub fn new(
        namespace: impl Into<Cow<'static, str>>,
        name: impl Into<Cow<'static, str>>,
        version: impl Into<Cow<'static, str>>,
        payload: P,
    ) -> Self {
        Self {
            namespace: namespace.into(),
            name: name.into(),
            version: version.into(),
            payload,
        }
    }

    /// The header namespace, such as `port1/systems/zero/capability-interfaces/power`.
    #[must_use]
    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    /// The message name, such as `turn-off`.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The interface version, such as `1.0`.
    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Changes the body in place, for optional fields the builder does not take.
    #[must_use]
    pub fn with(mut self, edit: impl FnOnce(&mut P)) -> Self {
        edit(&mut self.payload);
        self
    }
}

impl<P: Serialize> Serialize for CapabilityMessage<P> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Header<'a> {
            namespace: &'a str,
            name: &'a str,
            version: &'a str,
        }
        #[derive(Serialize)]
        struct Envelope<'a, P> {
            header: Header<'a>,
            body: &'a P,
        }
        Envelope {
            header: Header {
                namespace: &self.namespace,
                name: &self.name,
                version: &self.version,
            },
            body: &self.payload,
        }
        .serialize(serializer)
    }
}

/// A capability attribute of value type `T`, identified by interface namespace and name.
pub struct Attribute<T> {
    namespace: &'static str,
    name: &'static str,
    value: PhantomData<fn() -> T>,
}

impl<T> Attribute<T> {
    #[must_use]
    pub const fn new(namespace: &'static str, name: &'static str) -> Self {
        Self {
            namespace,
            name,
            value: PhantomData,
        }
    }

    #[must_use]
    pub const fn namespace(&self) -> &'static str {
        self.namespace
    }

    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.name
    }
}

impl<T: DeserializeOwned> Attribute<T> {
    /// Decodes an attribute value.
    ///
    /// # Errors
    ///
    /// [`crate::Error::Decode`] when the value does not match `T`.
    pub fn decode(&self, value: &serde_json::Value) -> Result<T, crate::Error> {
        T::deserialize(value).map_err(|error| crate::Error::Decode(format!("attribute {}: {error}", self.name)))
    }
}

impl<T> Clone for Attribute<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Attribute<T> {}

impl<T> fmt::Debug for Attribute<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Attribute")
            .field("namespace", &self.namespace)
            .field("name", &self.name)
            .finish()
    }
}

/// Marks `Self` as a variant of the raw-JSON union `U` (see `U::decode`).
pub trait UnionVariant<U>: Serialize + DeserializeOwned {
    /// The variant's structural check: required keys and constant values (such as a
    /// capability message's header namespace, name and version).
    fn fits(value: &serde_json::Value) -> bool;
}
