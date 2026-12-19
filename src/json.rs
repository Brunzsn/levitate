//! JSON conversion between Levitas values and serde_json values.
//!
//! The conversion is explicit and strict: host values, functions, modules,
//! errors, and bytes are rejected when serializing to JSON; JSON object keys
//! must be Levitas strings. Objects preserve insertion order.

use levitas_plugin::abi::{
    LV_TAG_BOOL, LV_TAG_BYTES, LV_TAG_ERROR, LV_TAG_FLOAT, LV_TAG_INT, LV_TAG_LIST, LV_TAG_MAP,
    LV_TAG_NONE, LV_TAG_STRING,
};
use levitas_plugin::{Context, Error, Value};
use serde_json::{Map, Number, Value as JsonValue};

const MAX_JSON_DEPTH: usize = 128;

/// Convert a Levitas value into a JSON value.
pub fn value_to_json(value: &Value) -> Result<JsonValue, Error> {
    convert_value(value, 0)
}

fn convert_value(value: &Value, depth: usize) -> Result<JsonValue, Error> {
    if depth > MAX_JSON_DEPTH {
        return Err(Error::new("value", "value nesting is too deep for JSON"));
    }
    match value.tag() {
        LV_TAG_NONE => Ok(JsonValue::Null),
        LV_TAG_BOOL => Ok(JsonValue::Bool(value.as_bool()?)),
        LV_TAG_INT => Ok(JsonValue::Number(Number::from(value.as_int()?))),
        LV_TAG_FLOAT => {
            let number = value.as_float()?;
            match Number::from_f64(number) {
                Some(json_number) => Ok(JsonValue::Number(json_number)),
                None => Err(Error::new(
                    "value",
                    format!("cannot serialize non-finite number {} to JSON", number),
                )),
            }
        }
        LV_TAG_STRING => Ok(JsonValue::String(value.as_str()?.to_string())),
        LV_TAG_BYTES => Err(Error::new("type", "cannot serialize bytes to JSON")),
        LV_TAG_LIST => {
            let items = value.as_list()?;
            let mut output = Vec::with_capacity(items.len());
            for item in items {
                output.push(convert_value(&item, depth + 1)?);
            }
            Ok(JsonValue::Array(output))
        }
        LV_TAG_MAP => {
            let pairs = value.as_map()?;
            let mut object = Map::new();
            for (key, item) in pairs {
                let key_text = match key.tag() {
                    LV_TAG_STRING => key.as_str()?.to_string(),
                    _ => {
                        return Err(Error::new(
                            "type",
                            format!("JSON object keys must be strings, got {}", key.type_name()),
                        ));
                    }
                };
                let converted = convert_value(&item, depth + 1)?;
                object.insert(key_text, converted);
            }
            Ok(JsonValue::Object(object))
        }
        LV_TAG_ERROR => Err(Error::new("type", "cannot serialize error value to JSON")),
        _ => Err(Error::new(
            "type",
            format!("cannot serialize {} to JSON", value.type_name()),
        )),
    }
}

/// Serialize a Levitas value to compact JSON bytes.
pub fn json_stringify(value: &Value) -> Result<Vec<u8>, Error> {
    let json = value_to_json(value)?;
    serde_json::to_vec(&json)
        .map_err(|err| Error::new("value", format!("failed to serialize JSON: {}", err)))
}

/// Parse UTF-8 JSON bytes into Levitas values.
pub fn parse_json(ctx: &mut Context, input: &[u8]) -> Result<Value, Error> {
    let json: JsonValue = serde_json::from_slice(input)
        .map_err(|err| Error::new("parse", format!("invalid JSON: {}", err)))?;
    json_to_value(ctx, &json)
}

/// Convert a parsed JSON value into Levitas values.
pub fn json_to_value(ctx: &mut Context, json: &JsonValue) -> Result<Value, Error> {
    convert_json(ctx, json, 0)
}

fn convert_json(ctx: &mut Context, json: &JsonValue, depth: usize) -> Result<Value, Error> {
    if depth > MAX_JSON_DEPTH {
        return Err(Error::new("value", "JSON nesting is too deep"));
    }
    match json {
        JsonValue::Null => Ok(Value::none()),
        JsonValue::Bool(value) => Ok(Value::bool(*value)),
        JsonValue::Number(number) => {
            if let Some(integer) = number.as_i64() {
                Ok(Value::int(integer))
            } else if let Some(float) = number.as_f64() {
                Ok(Value::float(float))
            } else {
                Err(Error::new(
                    "value",
                    format!("JSON number '{}' is out of range", number),
                ))
            }
        }
        JsonValue::String(text) => Ok(Value::str(text)),
        JsonValue::Array(items) => {
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                values.push(convert_json(ctx, item, depth + 1)?);
            }
            Ok(Value::list(values))
        }
        JsonValue::Object(object) => {
            let mut pairs = Vec::with_capacity(object.len());
            for (key, value) in object {
                let converted = convert_json(ctx, value, depth + 1)?;
                pairs.push((Value::str(key), converted));
            }
            ctx.map(pairs)
        }
    }
}
