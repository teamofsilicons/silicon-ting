use crate::error::{Error, Result};
use serde::{
    Deserialize, Deserializer,
    de::{self, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Map, Value};
use std::fmt;

// serde_json normally accepts duplicate keys; proofs and stored fingerprints must not disagree.
struct Strict(Value);
impl<'de> Deserialize<'de> for Strict {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Strict;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("JSON with unique object keys")
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> std::result::Result<Strict, E> {
                Ok(Strict(v.into()))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> std::result::Result<Strict, E> {
                Ok(Strict(v.into()))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> std::result::Result<Strict, E> {
                Ok(Strict(v.into()))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> std::result::Result<Strict, E> {
                serde_json::Number::from_f64(v)
                    .map(|n| Strict(Value::Number(n)))
                    .ok_or_else(|| E::custom("non-finite number"))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Strict, E> {
                Ok(Strict(v.into()))
            }
            fn visit_string<E: de::Error>(self, v: String) -> std::result::Result<Strict, E> {
                Ok(Strict(v.into()))
            }
            fn visit_none<E: de::Error>(self) -> std::result::Result<Strict, E> {
                Ok(Strict(Value::Null))
            }
            fn visit_unit<E: de::Error>(self) -> std::result::Result<Strict, E> {
                Ok(Strict(Value::Null))
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut a: A,
            ) -> std::result::Result<Strict, A::Error> {
                let mut v = vec![];
                while let Some(x) = a.next_element::<Strict>()? {
                    v.push(x.0)
                }
                Ok(Strict(v.into()))
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut a: A,
            ) -> std::result::Result<Strict, A::Error> {
                let mut m = Map::new();
                while let Some(k) = a.next_key::<String>()? {
                    if m.contains_key(&k) {
                        return Err(de::Error::custom("duplicate JSON key"));
                    }
                    m.insert(k, a.next_value::<Strict>()?.0);
                }
                Ok(Strict(m.into()))
            }
        }
        d.deserialize_any(V)
    }
}
pub fn size(bytes: usize, max: usize) -> Result<()> {
    if bytes > max {
        return Err(Error::new(
            413,
            "payload_too_large",
            "The request exceeds its byte limit.",
            "Reduce the request size; it was not accepted.",
        ));
    }
    Ok(())
}
pub fn parse(bytes: &[u8], max: usize) -> Result<Value> {
    size(bytes.len(), max)?;
    let mut d = serde_json::Deserializer::from_slice(bytes);
    let v = Strict::deserialize(&mut d)?.0;
    d.end()?;
    if !v.is_object() {
        return Err(Error::invalid("The request must be a JSON object."));
    }
    Ok(v)
}
pub fn fields(v: &Value, allowed: &[&str], required: &[&str]) -> Result<()> {
    let m = v
        .as_object()
        .ok_or_else(|| Error::invalid("Expected a JSON object."))?;
    for k in m.keys() {
        if !allowed.contains(&k.as_str()) {
            return Err(Error::invalid(format!("Unknown field: {k}")));
        }
    }
    for k in required {
        if !m.contains_key(*k) {
            return Err(Error::invalid(format!("Missing field: {k}")));
        }
    }
    Ok(())
}
pub fn string<'a>(v: &'a Value, k: &str, max: usize) -> Result<&'a str> {
    let s = v[k]
        .as_str()
        .ok_or_else(|| Error::invalid(format!("{k} must be a string.")))?;
    if s.is_empty() || s.len() > max || s.chars().any(char::is_control) {
        return Err(Error::invalid(format!(
            "{k} must contain 1–{max} UTF-8 bytes without control characters."
        )));
    }
    Ok(s)
}
pub fn text<'a>(v: &'a Value, k: &str, max: usize) -> Result<&'a str> {
    let s = v[k]
        .as_str()
        .ok_or_else(|| Error::invalid(format!("{k} must be text.")))?;
    if s.trim().is_empty() || s.len() > max {
        return Err(Error::invalid(format!("{k} must contain 1–{max} bytes.")));
    }
    Ok(s)
}
pub fn segment(s: &str) -> bool {
    let mut c = s.chars();
    c.next().is_some_and(|c| c.is_ascii_lowercase())
        && c.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}
pub fn app_id(s: &str) -> bool {
    s.len() <= 80 && segment(s)
}
pub fn actor_kind(s: &str) -> Option<&'static str> {
    let (kind, handle, max) = if let Some(handle) = s.strip_prefix("c:") {
        ("carbon", handle, 30)
    } else {
        ("silicon", s.strip_prefix("si:")?, 50)
    };
    let valid = |part: &str, max| {
        (3..=max).contains(&part.len())
            && part
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-')
    };
    // Accounts owns identity. The optional work-account suffix is part of its public
    // handle; Ting still keys all access and notification storage by the account UUID.
    let accepted = match handle.split_once('.') {
        Some((local, org)) => valid(local, 30) && valid(org, 30),
        None => valid(handle, max),
    };
    accepted.then_some(kind)
}

pub fn type_parts(s: &str) -> Result<(&str, &str)> {
    let (app, ting) = s.split_once('.').ok_or_else(|| {
        Error::invalid("A type must be <app-id>.<tingid>; tingid must be alphanumeric.")
    })?;
    if s.len() > 255
        || !app_id(app)
        || ting.is_empty()
        || !ting.bytes().all(|c| c.is_ascii_alphanumeric())
    {
        return Err(Error::invalid(
            "A type must be <app-id>.<tingid>; tingid must be alphanumeric, without nesting.",
        ));
    }
    Ok((app, ting))
}

pub fn schema(value: &Value) -> Result<jsonschema::Validator> {
    if !value.is_object() && !value.is_boolean() {
        return Err(Error::invalid(
            "schema must be a JSON Schema object or boolean.",
        ));
    }
    if value.to_string().len() > 64 * 1024 {
        return Err(Error::invalid("schema must not exceed 64 KiB."));
    }
    fn local_refs(value: &Value) -> bool {
        match value {
            Value::Object(map) => map.iter().all(|(key, value)| {
                (!matches!(key.as_str(), "$ref" | "$dynamicRef" | "$recursiveRef")
                    || value.as_str().is_some_and(|s| s.starts_with('#')))
                    && local_refs(value)
            }),
            Value::Array(items) => items.iter().all(local_refs),
            _ => true,
        }
    }
    if !local_refs(value) {
        return Err(Error::invalid(
            "Schema references must be local fragments; remote and file references are not supported.",
        ));
    }
    jsonschema::validator_for(value)
        .map_err(|error| Error::invalid(format!("Invalid JSON Schema: {error}")))
}
pub fn ids(v: &Value, key: &str, empty: bool) -> Result<Vec<String>> {
    let arr = v[key]
        .as_array()
        .ok_or_else(|| Error::invalid(format!("{key} must be an array of IDs.")))?;
    if arr.len() > 100 || (!empty && arr.is_empty()) {
        return Err(Error::invalid(format!(
            "{key} requires {}–100 IDs.",
            if empty { 0 } else { 1 }
        )));
    }
    let mut out = vec![];
    for id in arr {
        let id = id
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 255 && !s.chars().any(char::is_control))
            .ok_or_else(|| Error::invalid("Invalid ID in list."))?;
        if !out.iter().any(|x| x == id) {
            out.push(id.to_owned())
        }
    }
    Ok(out)
}
pub fn optional_bool(v: &Value, k: &str) -> Result<Option<bool>> {
    match v.get(k) {
        None => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        _ => Err(Error::invalid(format!("{k} must be a boolean."))),
    }
}
pub fn preference(v: &Value, write: bool) -> Result<()> {
    fields(
        v,
        if write {
            &["app_id", "type", "from", "mode", "enabled"]
        } else {
            &["app_id", "type", "from"]
        },
        &[],
    )?;
    if v.get("from").is_some() {
        string(v, "from", 255)?;
        if v.get("app_id").is_some() || v.get("type").is_some() {
            return Err(Error::invalid(
                "A sender preference cannot also specify an app or type.",
            ));
        }
    } else {
        let app = string(v, "app_id", 80)?;
        if !app_id(app) {
            return Err(Error::invalid(
                "app_id must be a Silicon Apps application ID.",
            ));
        }
        if let Some(typ) = v.get("type").filter(|x| !x.is_null()) {
            let typ = typ
                .as_str()
                .ok_or_else(|| Error::invalid("type must be text."))?;
            let legacy = typ.split('.').collect::<Vec<_>>();
            let legacy_reset = !write
                && legacy.len() == 3
                && app_id(legacy[0])
                && segment(legacy[1])
                && segment(legacy[2]);
            if !legacy_reset {
                type_parts(typ)?;
            }
        }
    }
    if write {
        if v.get("mode").is_some() && v.get("enabled").is_some() {
            return Err(Error::invalid("Specify mode, not both mode and enabled."));
        }
        if let Some(mode) = v.get("mode") {
            if !mode
                .as_str()
                .is_some_and(|s| ["allowed", "silent", "blocked"].contains(&s))
            {
                return Err(Error::invalid("mode must be allowed, silent, or blocked."));
            }
        } else if optional_bool(v, "enabled")?.is_none() {
            return Err(Error::invalid("mode is required."));
        }
    }
    Ok(())
}

pub fn filters(b: &Value) -> Result<()> {
    if let Some(mode) = b.get("mode")
        && !mode
            .as_str()
            .is_some_and(|s| ["allowed", "silent", "blocked"].contains(&s))
    {
        return Err(Error::invalid("mode must be allowed, silent, or blocked."));
    }

    if b.get("app_id")
        .is_some_and(|v| !v.as_str().is_some_and(app_id))
    {
        return Err(Error::invalid(
            "app_id must be a Silicon Apps application ID.",
        ));
    }
    if b.get("for").is_some_and(|v| {
        !v.as_str()
            .is_some_and(|s| actor_kind(s).is_some() || uuid::Uuid::parse_str(s).is_ok())
    }) {
        return Err(Error::invalid(
            "for must be an account UUID or a complete c:<handle> / si:<handle> identity.",
        ));
    }
    for k in ["app_id", "for", "id", "type", "cursor", "deliveries_cursor"] {
        if b.get(k).is_some() {
            string(b, k, if k.ends_with("cursor") { 4096 } else { 255 })?;
        }
    }
    for k in ["read", "silent"] {
        optional_bool(b, k)?;
    }
    if let Some(limit) = b.get("limit")
        && !limit.as_u64().is_some_and(|n| (1..=100).contains(&n))
    {
        return Err(Error::invalid("limit must be an integer from 1 to 100."));
    }
    if let Some(t) = b.get("type").and_then(Value::as_str) {
        type_parts(t)?;
    }
    Ok(())
}

#[cfg(test)]
mod account_identity_tests {
    use super::actor_kind;

    #[test]
    fn accepts_personal_and_work_account_identifiers() {
        for (id, kind) in [
            ("c:alice", "carbon"),
            ("si:assistant", "silicon"),
            ("c:alice.design_org", "carbon"),
            ("si:assistant.design-org", "silicon"),
        ] {
            assert_eq!(actor_kind(id), Some(kind), "{id}");
        }
    }

    #[test]
    fn rejects_malformed_or_ambiguous_work_identifiers() {
        for id in [
            "c:alice.org.extra",
            "c:.org",
            "c:alice.",
            "c:ab.org",
            "si:assistant.ab",
            "c:alice.ORG",
            "c:alice.org/name",
            "c:alice.org%2fother",
            "c:alice..org",
        ] {
            assert_eq!(actor_kind(id), None, "{id}");
        }
    }
}
