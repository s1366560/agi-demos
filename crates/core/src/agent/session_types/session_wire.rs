use std::borrow::Cow;

use serde::{de::Error as _, ser::Error as _, Deserialize, Deserializer, Serialize, Serializer};

use super::*;

#[derive(Serialize, Deserialize)]
struct WireEnvelope<'a, Payload> {
    seq: SessionSeq,
    timestamp_ms: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    ignorable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    surface_op: Option<Cow<'a, SurfaceOp>>,
    #[serde(default, skip_serializing_if = "<[SessionSeq]>::is_empty")]
    source_event_seqs: Cow<'a, [SessionSeq]>,
    #[serde(default)]
    generation_digest: Cow<'a, str>,
    payload: Payload,
}

#[derive(Serialize)]
#[serde(untagged)]
enum PayloadRef<'a> {
    Known(&'a SessionEventPayload),
    Future(&'a Value),
}

const INVALID_FUTURE_EVENT: &str =
    "unknown session payload requires an ignorable non-surface event with only prior sources";

fn is_safe_future(
    seq: SessionSeq,
    ignorable: bool,
    has_surface_op: bool,
    sources: &[SessionSeq],
) -> bool {
    ignorable && !has_surface_op && sources.iter().all(|&source| source < seq)
}

impl SessionEventEnvelope {
    pub(crate) fn validate_for_replay(&self) -> crate::ports::CoreResult<()> {
        use crate::ports::CoreError;
        if matches!(self.payload, SessionEventPayload::PluginCustom { .. })
            && (!self.ignorable || self.surface_op.is_some())
        {
            return Err(CoreError::Storage(
                "plugin events must be ignorable and off surface".into(),
            ));
        }
        if matches!(
            self.payload,
            SessionEventPayload::Unknown { .. } | SessionEventPayload::FutureWire(_)
        ) && !self.ignorable
        {
            return Err(CoreError::Storage(format!(
                "unrecognized required event at seq {}",
                self.seq
            )));
        }
        if let Some(cited) = self.source_event_seqs.iter().find(|&&seq| seq >= self.seq) {
            return Err(CoreError::Storage(format!(
                "source_event_seq {cited} must precede event seq {}",
                self.seq
            )));
        }
        Ok(())
    }
}

impl Serialize for SessionEventEnvelope {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if matches!(
            &self.payload,
            SessionEventPayload::PluginCustom { .. } | SessionEventPayload::FutureWire(_)
        ) && !is_safe_future(
            self.seq,
            self.ignorable,
            self.surface_op.is_some(),
            &self.source_event_seqs,
        ) {
            return Err(S::Error::custom(INVALID_FUTURE_EVENT));
        }
        let payload = match &self.payload {
            SessionEventPayload::FutureWire(opaque) => PayloadRef::Future(opaque.wire()),
            known => PayloadRef::Known(known),
        };
        WireEnvelope {
            seq: self.seq,
            timestamp_ms: self.timestamp_ms,
            ignorable: self.ignorable,
            surface_op: self.surface_op.as_ref().map(Cow::Borrowed),
            source_event_seqs: Cow::Borrowed(&self.source_event_seqs),
            generation_digest: Cow::Borrowed(&self.generation_digest),
            payload,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for SessionEventEnvelope {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = WireEnvelope::<Value>::deserialize(deserializer)?;
        let tag = wire
            .payload
            .get("type")
            .and_then(Value::as_str)
            .filter(|tag| !tag.trim().is_empty())
            .ok_or_else(|| D::Error::custom("session payload requires a nonempty type"))?;
        if tag == "plugin_custom"
            && !is_safe_future(
                wire.seq,
                wire.ignorable,
                wire.surface_op.is_some(),
                &wire.source_event_seqs,
            )
        {
            return Err(D::Error::custom(INVALID_FUTURE_EVENT));
        }
        let payload = if known_payload_tag(tag) {
            serde_json::from_value(wire.payload).map_err(D::Error::custom)?
        } else {
            if !is_safe_future(
                wire.seq,
                wire.ignorable,
                wire.surface_op.is_some(),
                &wire.source_event_seqs,
            ) {
                return Err(D::Error::custom(INVALID_FUTURE_EVENT));
            }
            SessionEventPayload::FutureWire(FutureSessionPayload(wire.payload))
        };
        Ok(Self {
            seq: wire.seq,
            timestamp_ms: wire.timestamp_ms,
            ignorable: wire.ignorable,
            surface_op: wire.surface_op.map(Cow::into_owned),
            source_event_seqs: wire.source_event_seqs.into_owned(),
            generation_digest: wire.generation_digest.into_owned(),
            payload,
        })
    }
}
