//! Tools users build (TOOLS.md 3.4): Python scripts whose public functions are tools, and HTTP
//! tools from OpenAPI operations. A definition's tools are worked out when it is saved
//! ([`describe`]) and kept in `tools.custom[].functions`, so registering them runs nothing.
//!
//! Scripts run out of process (TOOLS.md 3.5): `python3 -I` in a fresh folder with a clean
//! environment, a timeout and an output cap; on Linux with `bwrap` installed, also without the
//! network (unless the tool asks for it) and with only that folder writable.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use orca_abstractions::{Tool, ToolContext, ToolResult, ToolRiskLevel};
use orca_core::agent::ToolRegistry;
use orca_core::config::{CustomFunctionConfig, CustomToolConfig, CustomToolSetting, OrcaConfig};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The registry tag custom tools are registered under (so they can be replaced together).
pub const TAG: &str = "custom";
/// Output a script may write before it is cut off.
const OUTPUT_CAP: usize = 256 * 1024;
const MAX_TIMEOUT: u32 = 300;
const RESULT_MARK: &str = "\u{1e}ABHOTH-RESULT ";

/// The Python side: `describe` (parsed with `ast`, nothing runs) and `call`.
pub const RUNNER: &str = r#"
import ast, asyncio, contextlib, io, json, sys, traceback

MARK = "\x1eABHOTH-RESULT "
SIMPLE = {"str": {"type": "string"}, "int": {"type": "integer"}, "float": {"type": "number"},
          "bool": {"type": "boolean"}, "list": {"type": "array"}, "List": {"type": "array"},
          "dict": {"type": "object"}, "Dict": {"type": "object"}, "Any": {}}

def name_of(n):
    if isinstance(n, ast.Name): return n.id
    if isinstance(n, ast.Attribute): return n.attr
    return ""

def schema(n):
    if n is None: return {}
    if isinstance(n, ast.Constant) and isinstance(n.value, str):
        try: n = ast.parse(n.value, mode="eval").body
        except SyntaxError: return {}
    if isinstance(n, (ast.Name, ast.Attribute)):
        return dict(SIMPLE.get(name_of(n), {}))
    if isinstance(n, ast.BinOp) and isinstance(n.op, ast.BitOr):
        for side in (n.left, n.right):
            if not (isinstance(side, ast.Constant) and side.value is None):
                return schema(side)
        return {}
    if isinstance(n, ast.Subscript):
        base, s = name_of(n.value), n.slice
        elts = s.elts if isinstance(s, ast.Tuple) else [s]
        if base == "Literal":
            vals = [e.value for e in elts if isinstance(e, ast.Constant)]
            out = {"enum": vals}
            if vals and all(isinstance(v, str) for v in vals): out["type"] = "string"
            elif vals and all(isinstance(v, bool) for v in vals): out["type"] = "boolean"
            elif vals and all(isinstance(v, int) for v in vals): out["type"] = "integer"
            return out
        if base in ("Optional", "Union"):
            for e in elts:
                if not (isinstance(e, ast.Constant) and e.value is None):
                    return schema(e)
            return {}
        if base in ("list", "List", "Sequence", "tuple", "Tuple", "set", "Set"):
            items = schema(elts[0]) if elts else {}
            return {"type": "array", "items": items} if items else {"type": "array"}
        if base in ("dict", "Dict", "Mapping"):
            return {"type": "object"}
        if base == "Annotated" and elts:
            out = schema(elts[0])
            if len(elts) > 1 and isinstance(elts[1], ast.Constant) and isinstance(elts[1].value, str):
                out["description"] = elts[1].value
            return out
    return {}

def parse_doc(doc):
    if not doc: return "", {}
    lines, desc, params, in_args = doc.splitlines(), [], {}, False
    for raw in lines:
        line = raw.strip()
        if line.startswith(":param "):
            rest = line[len(":param "):]
            name, _, text = rest.partition(":")
            params[name.strip().split()[-1]] = text.strip()
            continue
        if line.startswith(":return") or line.startswith(":rtype"): continue
        if line in ("Args:", "Arguments:", "Parameters:"):
            in_args = True; continue
        if line in ("Returns:", "Raises:", "Yields:", "Examples:"):
            in_args = False; continue
        if in_args and line:
            name, sep, text = line.partition(":")
            if sep:
                params[name.split("(")[0].strip()] = text.strip()
            continue
        if not params and not in_args: desc.append(line)
    return " ".join(x for x in desc if x).strip(), params

def describe(code):
    tree = ast.parse(code, "tool.py")
    settings, funcs = {}, []
    for node in tree.body:
        if isinstance(node, ast.Assign) and any(isinstance(t, ast.Name) and t.id == "SETTINGS" for t in node.targets):
            settings = ast.literal_eval(node.value)
    for node in tree.body:
        if not isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) or node.name.startswith("_"):
            continue
        desc, pdesc = parse_doc(ast.get_docstring(node))
        a = node.args
        pos = a.posonlyargs + a.args
        defaults = [None] * (len(pos) - len(a.defaults)) + list(a.defaults)
        pairs = list(zip(pos, defaults)) + list(zip(a.kwonlyargs, a.kw_defaults))
        props, required = {}, []
        for arg, default in pairs:
            if arg.arg in ("self", "cls"): continue
            p = schema(arg.annotation)
            if arg.arg in pdesc and "description" not in p: p["description"] = pdesc[arg.arg]
            if default is None:
                required.append(arg.arg)
            else:
                try: p["default"] = ast.literal_eval(default)
                except Exception: pass
            props[arg.arg] = p
        params = {"type": "object", "properties": props}
        if required: params["required"] = required
        funcs.append({"name": node.name, "description": desc, "parameters": params})
    return {"description": (ast.get_docstring(tree) or "").strip().splitlines()[0] if ast.get_docstring(tree) else "",
            "functions": funcs, "settings": settings}

def call(code, fn, args, settings):
    g = {"__name__": "abhoth_tool", "settings": settings}
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        exec(compile(code, "tool.py", "exec"), g)
        f = g.get(fn)
        if fn.startswith("_") or not callable(f):
            raise NameError("tool.py has no public function '%s'" % fn)
        res = f(**args)
        if asyncio.iscoroutine(res): res = asyncio.run(res)
    printed = out.getvalue()
    if res is None: text = printed
    elif isinstance(res, str): text = res
    else: text = json.dumps(res, default=str, ensure_ascii=False)
    return {"result": text, "printed": printed}

def main():
    req = json.loads(sys.stdin.read())
    try:
        if req["mode"] == "describe": body = describe(req["code"])
        else: body = call(req["code"], req["function"], req.get("args") or {}, req.get("settings") or {})
        body["ok"] = True
    except SyntaxError as e:
        body = {"ok": False, "error": "SyntaxError: %s (line %s)" % (e.msg, e.lineno)}
    except BaseException as e:
        tb = traceback.format_exception(type(e), e, e.__traceback__)
        body = {"ok": False, "error": "".join(tb[-3:]).strip()}
    sys.stdout.write(MARK + json.dumps(body, default=str) + "\n")
    sys.stdout.flush()

main()
"#;

/// The tool names a definition makes.
pub fn tool_names(t: &CustomToolConfig) -> Vec<String> {
    t.functions.iter().map(|f| f.name.clone()).collect()
}

/// A valid tool or definition id: `a-z0-9_`, starting with a letter, 1-64 long.
pub fn valid_name(n: &str) -> bool {
    (1..=64).contains(&n.len())
        && n.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && n.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// One function of a custom definition as a tool.
pub struct CustomTool {
    def: Arc<CustomToolConfig>,
    function: CustomFunctionConfig,
    description: String,
}

#[async_trait::async_trait]
impl Tool for CustomTool {
    fn name(&self) -> &str {
        &self.function.name
    }
    fn description(&self) -> &str {
        &self.description
    }
    fn risk_level(&self) -> ToolRiskLevel {
        ToolRiskLevel::Dangerous
    }
    fn parameter_schema(&self) -> Value {
        if self.function.parameters.is_object() {
            self.function.parameters.clone()
        } else {
            json!({"type": "object", "properties": {}})
        }
    }
    fn permission_arg_name(&self) -> &str {
        "input"
    }
    fn affected_file_paths(&self, _args: &Value, _ctx: &ToolContext) -> Vec<String> {
        Vec::new()
    }
    async fn execute(&self, args: &Value, _ctx: &ToolContext) -> ToolResult {
        match run(&self.def, &self.function, args.clone()).await {
            Ok(text) => ToolResult::success(text),
            Err(e) => ToolResult::error(e),
        }
    }
}

/// The tools of every custom definition in `config`.
pub fn tools_of(config: &OrcaConfig) -> Vec<Arc<dyn Tool>> {
    let mut out: Vec<Arc<dyn Tool>> = Vec::new();
    for def in &config.tools.custom {
        let def_arc = Arc::new(def.clone());
        for f in &def.functions {
            if !valid_name(&f.name) {
                continue;
            }
            let description = if f.description.is_empty() {
                def.description.clone()
            } else {
                f.description.clone()
            };
            out.push(Arc::new(CustomTool {
                def: def_arc.clone(),
                function: f.clone(),
                description,
            }));
        }
    }
    out
}

/// Put `config`'s custom tools in `registry`, replacing the earlier ones. A custom tool never
/// replaces a built-in one of the same name (it is skipped and logged).
pub fn sync_registry(registry: &mut ToolRegistry, config: &OrcaConfig) {
    registry.remove_tagged(TAG);
    for t in tools_of(config) {
        if registry.resolve(t.name()).is_some() {
            tracing::warn!(
                "custom tool '{}' has a built-in tool's name: skipped",
                t.name()
            );
            continue;
        }
        registry.register_tagged(t, TAG);
    }
}

fn values_with_defaults(def: &CustomToolConfig) -> Map<String, Value> {
    let mut out = Map::new();
    for s in &def.settings {
        if let Some(d) = &s.default {
            out.insert(s.name.clone(), d.clone());
        }
    }
    for (k, v) in &def.values {
        out.insert(k.clone(), v.clone());
    }
    out
}

/// Run one function of a definition.
pub async fn run(
    def: &CustomToolConfig,
    f: &CustomFunctionConfig,
    args: Value,
) -> Result<String, String> {
    match def.kind.as_str() {
        "http" => run_http(def, f, args).await,
        _ => {
            let req = json!({
                "mode": "call",
                "code": def.code,
                "function": f.name,
                "args": if args.is_object() { args } else { json!({}) },
                "settings": values_with_defaults(def),
            });
            let body = run_python(&req, def.timeout_seconds, def.network).await?;
            if body["ok"].as_bool() == Some(true) {
                Ok(body["result"].as_str().unwrap_or("").to_string())
            } else {
                Err(body["error"]
                    .as_str()
                    .unwrap_or("The script failed.")
                    .to_string())
            }
        }
    }
}

/// The Test button: run `function` of `def` (described first when it has no functions yet).
pub async fn test(def: &CustomToolConfig, function: &str, args: Value) -> Result<String, String> {
    let functions = if def.functions.is_empty() {
        functions_from(&describe(def).await?)
    } else {
        def.functions.clone()
    };
    let f = functions
        .iter()
        .find(|f| f.name == function)
        .ok_or_else(|| format!("'{function}' is not one of this tool's functions."))?;
    run(def, f, args).await
}

/// The functions in a [`describe`] answer.
pub fn functions_from(described: &Value) -> Vec<CustomFunctionConfig> {
    described["functions"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|f| serde_json::from_value(f.clone()).ok())
                .collect()
        })
        .unwrap_or_default()
}

/// The settings a [`describe`] answer declares.
pub fn settings_from(described: &Value) -> Vec<CustomToolSetting> {
    let Some(obj) = described["settings"].as_object() else {
        return Vec::new();
    };
    obj.iter()
        .map(|(name, spec)| {
            let kind = spec["type"].as_str().unwrap_or("text");
            CustomToolSetting {
                name: name.clone(),
                kind: match kind {
                    "secret" | "int" | "bool" => kind.to_string(),
                    _ => "text".to_string(),
                },
                description: spec["description"].as_str().unwrap_or("").to_string(),
                default: spec.get("default").cloned(),
            }
        })
        .collect()
}

/// What a definition makes: `{functions, settings, description, sandboxed}`. Scripts are
/// parsed by Python's `ast` (nothing in them runs); HTTP definitions from their OpenAPI document.
pub async fn describe(def: &CustomToolConfig) -> Result<Value, String> {
    match def.kind.as_str() {
        "http" => crate::openapi_tools::describe(def),
        "script" => {
            let body =
                run_python(&json!({"mode": "describe", "code": def.code}), 20, false).await?;
            if body["ok"].as_bool() != Some(true) {
                return Err(body["error"]
                    .as_str()
                    .unwrap_or("The script can't be read.")
                    .to_string());
            }
            let mut body = body;
            for f in body["functions"].as_array().cloned().unwrap_or_default() {
                let n = f["name"].as_str().unwrap_or("");
                if !valid_name(n) {
                    return Err(format!(
                        "'{n}': a tool's name is lowercase letters, digits and '_' (up to 64), starting with a letter."
                    ));
                }
            }
            body["sandboxed"] = json!(sandbox().is_some());
            Ok(body)
        }
        other => Err(format!("Unknown kind of tool '{other}'.")),
    }
}

fn python() -> String {
    if let Some(p) = orca_core::brand::env_var("PYTHON").filter(|p| !p.is_empty()) {
        return p;
    }
    if cfg!(windows) {
        "python".into()
    } else {
        "python3".into()
    }
}

/// `bwrap` on Linux when it is installed and can make namespaces here (inside most containers
/// it can't: then scripts run without it, and the editor says so). Probed once.
fn sandbox() -> Option<PathBuf> {
    static PROBE: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    PROBE
        .get_or_init(|| {
            if !cfg!(target_os = "linux") {
                return None;
            }
            let bwrap = ["/usr/bin/bwrap", "/bin/bwrap", "/usr/local/bin/bwrap"]
                .iter()
                .map(PathBuf::from)
                .find(|p| p.is_file())?;
            let works = std::process::Command::new(&bwrap)
                .args([
                    "--ro-bind",
                    "/",
                    "/",
                    "--unshare-all",
                    "--die-with-parent",
                    "true",
                ])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if !works {
                tracing::info!("bwrap can't make namespaces here: script tools run without it");
            }
            works.then_some(bwrap)
        })
        .clone()
}

static SEQ: AtomicU64 = AtomicU64::new(0);

/// A fresh folder for one run, removed when dropped.
struct RunDir(PathBuf);

impl RunDir {
    fn new() -> std::io::Result<Self> {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("abhoth-tool-{}-{n}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for RunDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn command_for(dir: &Path, network: bool) -> tokio::process::Command {
    let runner = dir.join("runner.py");
    let py = python();
    let mut cmd = match sandbox() {
        Some(bwrap) => {
            let mut c = tokio::process::Command::new(bwrap);
            for ro in ["/usr", "/lib", "/lib64", "/bin", "/sbin", "/etc"] {
                if Path::new(ro).exists() {
                    c.args(["--ro-bind", ro, ro]);
                }
            }
            let d = dir.to_string_lossy().to_string();
            c.args(["--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"]);
            c.args([
                "--bind",
                &d,
                &d,
                "--chdir",
                &d,
                "--unshare-all",
                "--die-with-parent",
            ]);
            if network {
                c.arg("--share-net");
            }
            c.arg("--").arg(&py);
            c
        }
        None => tokio::process::Command::new(&py),
    };
    cmd.arg("-I").arg(&runner).current_dir(dir);
    cmd.env_clear();
    for k in ["PATH", "LANG", "SYSTEMROOT", "SystemRoot", "WINDIR"] {
        if let Ok(v) = std::env::var(k) {
            cmd.env(k, v);
        }
    }
    cmd.env("HOME", dir)
        .env("TMPDIR", dir)
        .env("TEMP", dir)
        .env("TMP", dir);
    cmd.env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONDONTWRITEBYTECODE", "1");
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    cmd
}

/// Run the runner with `req` on stdin; the JSON it answers with.
async fn run_python(req: &Value, timeout_seconds: u32, network: bool) -> Result<Value, String> {
    let dir = RunDir::new().map_err(|e| format!("No folder to run the script in: {e}"))?;
    std::fs::write(dir.0.join("runner.py"), RUNNER).map_err(|e| e.to_string())?;
    let mut child = command_for(&dir.0, network)
        .spawn()
        .map_err(|e| format!("Python could not be started ({}): {e}", python()))?;
    let input = serde_json::to_vec(req).unwrap_or_default();
    let mut stdin = child.stdin.take().expect("piped stdin");
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let secs = timeout_seconds.clamp(1, MAX_TIMEOUT);
    let work = async {
        stdin.write_all(&input).await.map_err(|e| e.to_string())?;
        drop(stdin);
        let mut out = Vec::new();
        let mut err = Vec::new();
        let read_out = async {
            let mut buf = [0u8; 8192];
            loop {
                let n = stdout.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                if out.len() < OUTPUT_CAP + 4096 {
                    out.extend_from_slice(&buf[..n]);
                }
            }
        };
        let read_err = async {
            let _ = (&mut stderr).take(16 * 1024).read_to_end(&mut err).await;
        };
        tokio::join!(read_out, read_err);
        let _ = child.wait().await;
        Ok::<_, String>((out, err))
    };
    let (out, err) = tokio::time::timeout(Duration::from_secs(u64::from(secs)), work)
        .await
        .map_err(|_| format!("The script ran for more than {secs} seconds and was stopped."))??;
    let text = String::from_utf8_lossy(&out);
    let Some(at) = text.rfind(RESULT_MARK) else {
        let e = String::from_utf8_lossy(&err);
        return Err(format!(
            "The script stopped without an answer.{}",
            if e.trim().is_empty() {
                String::new()
            } else {
                format!(" {}", tail(e.trim(), 2000))
            }
        ));
    };
    let mut body: Value = serde_json::from_str(text[at + RESULT_MARK.len()..].trim())
        .map_err(|e| format!("The script's answer can't be read: {e}"))?;
    if let Some(r) = body.get("result").and_then(Value::as_str)
        && r.len() > OUTPUT_CAP
    {
        let mut cut = OUTPUT_CAP;
        while !r.is_char_boundary(cut) {
            cut -= 1;
        }
        body["result"] = json!(format!("{}\n[output cut at 256 KB]", &r[..cut]));
    }
    Ok(body)
}

fn tail(s: &str, n: usize) -> &str {
    if s.len() <= n {
        return s;
    }
    let mut at = s.len() - n;
    while !s.is_char_boundary(at) {
        at += 1;
    }
    &s[at..]
}

async fn run_http(
    def: &CustomToolConfig,
    f: &CustomFunctionConfig,
    args: Value,
) -> Result<String, String> {
    crate::openapi_tools::call(def, f, &values_with_defaults(def), args).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(valid_name("weather"));
        assert!(valid_name("get_weather2"));
        assert!(!valid_name("Weather"));
        assert!(!valid_name("2go"));
        assert!(!valid_name(""));
        assert!(!valid_name("a-b"));
    }

    #[test]
    fn registry_sync_replaces_and_never_shadows() {
        let mut config = OrcaConfig::default();
        config.tools.custom.push(CustomToolConfig {
            id: "demo".into(),
            functions: vec![
                CustomFunctionConfig {
                    name: "hello".into(),
                    parameters: json!({"type": "object", "properties": {}}),
                    ..Default::default()
                },
                CustomFunctionConfig {
                    name: "bash".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        let mut r = crate::build_registry(&OrcaConfig::default());
        let before = r.all().len();
        sync_registry(&mut r, &config);
        assert_eq!(r.all().len(), before + 1);
        assert_eq!(
            r.resolve("bash").unwrap().risk_level(),
            ToolRiskLevel::Dangerous
        );
        assert!(r.resolve("hello").is_some());
        config.tools.custom.clear();
        sync_registry(&mut r, &config);
        assert!(r.resolve("hello").is_none());
        assert_eq!(r.all().len(), before);
    }
}
