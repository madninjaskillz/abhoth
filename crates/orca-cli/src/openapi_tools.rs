//! HTTP tools from an OpenAPI 3 document (TOOLS.md 3.4): each chosen operation is a tool whose
//! arguments are its path, query and header parameters and, for a JSON request body, `body`.
//! The base URL and an auth header are the tool's settings.

use std::time::Duration;

use orca_core::config::{CustomFunctionConfig, CustomToolConfig};
use serde_json::{Map, Value, json};

const METHODS: [&str; 5] = ["get", "post", "put", "patch", "delete"];
const RESPONSE_CAP: usize = 64 * 1024;

/// The settings every HTTP tool has.
pub fn default_settings() -> Value {
    json!({
        "auth_header": {"type": "text", "description": "Header the key is sent in (e.g. Authorization, X-API-Key).", "default": "Authorization"},
        "auth_value": {"type": "secret", "description": "The header's value (e.g. \"Bearer sk-...\"). Leave empty for none."},
    })
}

fn parse_spec(spec: &str) -> Result<Value, String> {
    let t = spec.trim();
    if t.is_empty() {
        return Err("Paste an OpenAPI document (JSON).".into());
    }
    let v: Value = serde_json::from_str(t).map_err(|e| {
        format!("The OpenAPI document isn't JSON ({e}). YAML: convert it to JSON first.")
    })?;
    if v.get("openapi").is_none() && v.get("swagger").is_none() {
        return Err("This isn't an OpenAPI document (no \"openapi\" field).".into());
    }
    if v.get("swagger").is_some() {
        return Err("Swagger 2 documents aren't supported: use OpenAPI 3.".into());
    }
    Ok(v)
}

/// `#/components/schemas/X` and the like, up to a depth (cycles stop there).
fn resolve(doc: &Value, v: &Value, depth: u32) -> Value {
    if depth > 8 {
        return json!({});
    }
    match v {
        Value::Object(o) => {
            if let Some(r) = o.get("$ref").and_then(Value::as_str) {
                let target = r
                    .strip_prefix("#/")
                    .map(|p| {
                        p.split('/')
                            .fold(doc, |acc, k| &acc[k.replace("~1", "/").replace("~0", "~")])
                    })
                    .cloned()
                    .unwrap_or(json!({}));
                return resolve(doc, &target, depth + 1);
            }
            Value::Object(
                o.iter()
                    .map(|(k, x)| (k.clone(), resolve(doc, x, depth + 1)))
                    .collect(),
            )
        }
        Value::Array(a) => Value::Array(a.iter().map(|x| resolve(doc, x, depth + 1)).collect()),
        other => other.clone(),
    }
}

/// `getPetById` -> `get_pet_by_id`; other characters become `_`.
pub fn snake(s: &str) -> String {
    let mut out = String::new();
    let mut prev_lower = false;
    for c in s.chars() {
        if c.is_ascii_uppercase() {
            if prev_lower && !out.ends_with('_') {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
            prev_lower = false;
        } else if c.is_ascii_alphanumeric() {
            out.push(c);
            prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        } else {
            if !out.ends_with('_') && !out.is_empty() {
                out.push('_');
            }
            prev_lower = false;
        }
    }
    let t = out.trim_matches('_').to_string();
    let t = if t.starts_with(|c: char| c.is_ascii_digit()) || t.is_empty() {
        format!("op_{t}")
    } else {
        t
    };
    t.chars().take(64).collect()
}

/// Every operation in the document: `(operationId or method_path, tool)`.
pub fn operations(doc: &Value) -> Vec<(String, CustomFunctionConfig)> {
    let mut out = Vec::new();
    let Some(paths) = doc["paths"].as_object() else {
        return out;
    };
    for (path, item) in paths {
        let shared: Vec<Value> = item["parameters"].as_array().cloned().unwrap_or_default();
        for method in METHODS {
            let Some(op) = item.get(method).filter(|o| o.is_object()) else {
                continue;
            };
            let op_id = op["operationId"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| format!("{method}_{path}"));
            let mut props = Map::new();
            let mut required = Vec::new();
            let mut path_params = Vec::new();
            let mut query = Vec::new();
            let mut header_params = Vec::new();
            let params = shared
                .iter()
                .chain(op["parameters"].as_array().into_iter().flatten())
                .map(|p| resolve(doc, p, 0));
            for p in params {
                let Some(name) = p["name"].as_str() else {
                    continue;
                };
                let place = p["in"].as_str().unwrap_or("query");
                let mut schema = p
                    .get("schema")
                    .cloned()
                    .unwrap_or(json!({"type": "string"}));
                if let Some(d) = p["description"].as_str()
                    && let Some(o) = schema.as_object_mut()
                {
                    o.entry("description").or_insert(json!(d));
                }
                match place {
                    "path" => path_params.push(name.to_string()),
                    "query" => query.push(name.to_string()),
                    "header" => header_params.push(name.to_string()),
                    _ => continue,
                }
                if place == "path" || p["required"].as_bool() == Some(true) {
                    required.push(json!(name));
                }
                props.insert(name.to_string(), schema);
            }
            let body_schema = op["requestBody"]["content"]["application/json"]["schema"].clone();
            let body = !body_schema.is_null();
            if body {
                let mut s = resolve(doc, &body_schema, 0);
                if let Some(o) = s.as_object_mut() {
                    o.entry("description")
                        .or_insert(json!("The JSON request body."));
                }
                props.insert("body".into(), s);
                if op["requestBody"]["required"].as_bool() == Some(true) {
                    required.push(json!("body"));
                }
            }
            let mut parameters = json!({"type": "object", "properties": props});
            if !required.is_empty() {
                parameters["required"] = Value::Array(required);
            }
            let description = op["summary"]
                .as_str()
                .or(op["description"].as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            out.push((
                op_id.clone(),
                CustomFunctionConfig {
                    name: snake(&op_id),
                    description: if description.is_empty() {
                        format!("{} {path}", method.to_uppercase())
                    } else {
                        description
                    },
                    parameters,
                    http: Some(json!({
                        "method": method.to_uppercase(),
                        "path": path,
                        "pathParams": path_params,
                        "query": query,
                        "headerParams": header_params,
                        "body": body,
                    })),
                },
            ));
        }
    }
    out
}

/// `{functions, operations, settings, description, baseUrl}` of an HTTP definition (its chosen
/// operations, else all of them).
pub fn describe(def: &CustomToolConfig) -> Result<Value, String> {
    let doc = parse_spec(&def.spec)?;
    let all = operations(&doc);
    if all.is_empty() {
        return Err("The document has no operations under \"paths\".".into());
    }
    let chosen: Vec<&CustomFunctionConfig> = all
        .iter()
        .filter(|(id, _)| def.operations.is_empty() || def.operations.iter().any(|o| o == id))
        .map(|(_, f)| f)
        .collect();
    Ok(json!({
        "description": doc["info"]["title"].as_str().unwrap_or(""),
        "functions": chosen,
        "operations": all.iter().map(|(id, f)| json!({"id": id, "name": f.name, "description": f.description, "http": f.http})).collect::<Vec<_>>(),
        "settings": default_settings(),
        "baseUrl": doc["servers"][0]["url"].as_str().unwrap_or(""),
        "sandboxed": false,
    }))
}

fn base_url(def: &CustomToolConfig) -> Result<String, String> {
    if !def.base_url.trim().is_empty() {
        return Ok(def.base_url.trim().trim_end_matches('/').to_string());
    }
    let doc = parse_spec(&def.spec)?;
    match doc["servers"][0]["url"].as_str() {
        Some(u) if u.starts_with("http://") || u.starts_with("https://") => {
            Ok(u.trim_end_matches('/').to_string())
        }
        _ => Err("Set the tool's base URL (the document has no absolute server URL).".into()),
    }
}

fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// The request one call makes: (method, url, headers, body).
pub type Request = (String, String, Vec<(String, String)>, Option<Value>);

/// The request one call makes.
pub fn build_request(
    base: &str,
    f: &CustomFunctionConfig,
    values: &Map<String, Value>,
    args: &Value,
) -> Result<Request, String> {
    let http = f.http.as_ref().ok_or("This tool has no HTTP operation.")?;
    let method = http["method"].as_str().unwrap_or("GET").to_string();
    let mut path = http["path"].as_str().unwrap_or("/").to_string();
    let list = |k: &str| -> Vec<String> {
        http[k]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    for p in list("pathParams") {
        let v = args.get(&p).ok_or_else(|| format!("Missing '{p}'."))?;
        path = path.replace(&format!("{{{p}}}"), &encode(&text_of(v)));
    }
    let mut q = Vec::new();
    for p in list("query") {
        if let Some(v) = args.get(&p).filter(|v| !v.is_null()) {
            match v {
                Value::Array(items) => {
                    for i in items {
                        q.push(format!("{}={}", encode(&p), encode(&text_of(i))));
                    }
                }
                other => q.push(format!("{}={}", encode(&p), encode(&text_of(other)))),
            }
        }
    }
    let mut url = format!("{base}{path}");
    if !q.is_empty() {
        url.push(if url.contains('?') { '&' } else { '?' });
        url.push_str(&q.join("&"));
    }
    let mut headers = Vec::new();
    for p in list("headerParams") {
        if let Some(v) = args.get(&p).filter(|v| !v.is_null()) {
            headers.push((p.clone(), text_of(v)));
        }
    }
    let auth_value = values.get("auth_value").map(text_of).unwrap_or_default();
    if !auth_value.is_empty() {
        let name = values
            .get("auth_header")
            .map(text_of)
            .filter(|h| !h.trim().is_empty())
            .unwrap_or_else(|| "Authorization".into());
        headers.push((name, auth_value));
    }
    let body = if http["body"].as_bool() == Some(true) {
        args.get("body").cloned()
    } else {
        None
    };
    Ok((method, url, headers, body))
}

/// Make the call; the answer's status and body (cut at 64 KB).
pub async fn call(
    def: &CustomToolConfig,
    f: &CustomFunctionConfig,
    values: &Map<String, Value>,
    args: Value,
) -> Result<String, String> {
    let base = base_url(def)?;
    let (method, url, headers, body) = build_request(&base, f, values, &args)?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(u64::from(
            def.timeout_seconds.clamp(1, 300),
        )))
        .build()
        .map_err(|e| e.to_string())?;
    let m = reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| e.to_string())?;
    let mut req = client.request(m, &url);
    for (k, v) in headers {
        req = req.header(k, v);
    }
    if let Some(b) = body {
        req = req.json(&b);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("{method} {url}: {e}"))?;
    let status = resp.status();
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    let mut text = String::from_utf8_lossy(&bytes[..bytes.len().min(RESPONSE_CAP)]).to_string();
    if bytes.len() > RESPONSE_CAP {
        text.push_str("\n[response cut at 64 KB]");
    }
    if status.is_success() {
        Ok(text)
    } else {
        Err(format!("HTTP {status}: {text}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC: &str = r##"{
      "openapi": "3.0.0",
      "info": {"title": "Pets"},
      "servers": [{"url": "https://pets.example.test/v1"}],
      "paths": {
        "/pets/{petId}": {
          "parameters": [{"name": "petId", "in": "path", "required": true, "schema": {"type": "string"}}],
          "get": {"operationId": "getPetById", "summary": "One pet",
                  "parameters": [{"name": "fields", "in": "query", "schema": {"type": "string"}}]}
        },
        "/pets": {
          "post": {"operationId": "createPet",
                   "requestBody": {"required": true, "content": {"application/json": {"schema": {"$ref": "#/components/schemas/Pet"}}}}}
        }
      },
      "components": {"schemas": {"Pet": {"type": "object", "properties": {"name": {"type": "string"}}}}}
    }"##;

    #[test]
    fn operations_become_tools() {
        let def = CustomToolConfig {
            id: "pets".into(),
            kind: "http".into(),
            spec: SPEC.into(),
            ..Default::default()
        };
        let d = describe(&def).unwrap();
        let fs = crate::custom_tools::functions_from(&d);
        assert_eq!(fs.len(), 2);
        let get = fs.iter().find(|f| f.name == "get_pet_by_id").unwrap();
        assert_eq!(get.parameters["required"], json!(["petId"]));
        let create = fs.iter().find(|f| f.name == "create_pet").unwrap();
        assert_eq!(
            create.parameters["properties"]["body"]["properties"]["name"]["type"],
            "string"
        );
        assert_eq!(d["baseUrl"], "https://pets.example.test/v1");

        let only = CustomToolConfig {
            operations: vec!["createPet".into()],
            ..def.clone()
        };
        assert_eq!(
            crate::custom_tools::functions_from(&describe(&only).unwrap()).len(),
            1
        );

        let mut values = Map::new();
        values.insert("auth_value".into(), json!("Bearer t"));
        let (m, url, headers, body) = build_request(
            "https://pets.example.test/v1",
            get,
            &values,
            &json!({"petId": "a b", "fields": "name"}),
        )
        .unwrap();
        assert_eq!(m, "GET");
        assert_eq!(url, "https://pets.example.test/v1/pets/a%20b?fields=name");
        assert_eq!(
            headers,
            vec![("Authorization".to_string(), "Bearer t".to_string())]
        );
        assert!(body.is_none());
    }

    #[test]
    fn snake_names() {
        assert_eq!(snake("getPetById"), "get_pet_by_id");
        assert_eq!(snake("get_/pets/{id}"), "get_pets_id");
        assert_eq!(snake("123"), "op_123");
    }

    #[test]
    fn bad_documents() {
        for s in ["", "nope", "{\"swagger\": \"2.0\"}", "{\"a\": 1}"] {
            let def = CustomToolConfig {
                kind: "http".into(),
                spec: s.into(),
                ..Default::default()
            };
            assert!(describe(&def).is_err(), "{s}");
        }
    }
}
