//! Frozen, local Ollama mutations of calibrated exported core terms.
use super::{
    mutations::{self, Graph, Site},
    study::{self, Input, Options},
};
use crate::{
    Result,
    artifacts::{sha256, write_json},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Seek, Write},
    path::Path,
    process::{Command, Stdio},
    time::Instant,
};

pub const DEFAULT_MODEL: &str = "gemma4:12b-it-q4_K_M";
const ENDPOINT: &str = "http://127.0.0.1:11434";

fn site_from(row: &Value) -> Result<Site> {
    Ok(Site {
        path: serde_json::from_value(row["path"].clone())?,
        ty: row["expected_type"].as_u64().ok_or("missing site type")?,
        depth: row["scope_depth"]
            .as_u64()
            .ok_or("missing site depth")?
            .try_into()?,
        kind: "model",
    })
}

fn prompt(original: &Value, context: Option<&Value>, depth: u32) -> Result<String> {
    let mut text = format!(
        "You are mutating one Lean kernel core-expression subtree. Return exactly one JSON object, with no prose. The replacement grammar is: {{\"original\":true}} (the original subtree), {{\"bvar\":N}} (a de Bruijn variable), {{\"app\":[EXPR,EXPR]}}, {{\"beta\":EXPR}} or {{\"let\":EXPR}}. For example, {{\"beta\":{{\"original\":true}}}} wraps the original; {{\"app\":[{{\"bvar\":0}},{{\"original\":true}}]}} applies the nearest variable to it. Choose exactly one operator per object. Beta and let are identity wrappers using the expected type at the site. Nest at most two operators around leaves. Variables must be integers 0 <= N < {depth}; 0 is the nearest binder. At depth zero no variables are in scope. Do not invent constants, binders, or declarations. Aim for a different expression that exercises type checking; it may be rejected by the kernel. Every request starts from the original subtree.\n\nOriginal subtree in Lean export tables (roots and expression references are numeric IDs; names and universe levels are separate tables; truncated=true means not all rows are shown):\n{}\n",
        serde_json::to_string(original)?
    );
    if let Some(context) = context {
        text.push_str("\nAdditional local expected type, binder and dependency-type context, in the same export representation:\n");
        text.push_str(&serde_json::to_string(context)?);
        text.push('\n');
    }
    Ok(text)
}

// A small unrolled schema enforces the same finite grammar in both context arms.
fn recipe_schema(scope: u32, nesting: u32) -> Value {
    let object = |key: &str, value: Value| json!({"type":"object","properties":{key:value},"required":[key],"additionalProperties":false});
    let mut choices = vec![object("original", json!({"const":true}))];
    if scope > 0 {
        choices.push(object(
            "bvar",
            json!({"type":"integer","enum":(0..scope).collect::<Vec<_>>() }),
        ));
    }
    if nesting > 0 {
        let inner = recipe_schema(scope, nesting - 1);
        choices.push(object("beta", inner.clone()));
        choices.push(object("let", inner.clone()));
        choices.push(object(
            "app",
            json!({"type":"array","items":inner,"minItems":2,"maxItems":2}),
        ));
    }
    json!({"anyOf":choices})
}

fn prepare(
    baseline: &Path,
    max_sites: usize,
    seeds: u32,
    model: &str,
    timeout_seconds: u32,
) -> Result<(Vec<Input>, Value)> {
    if !(1..=20).contains(&seeds)
        || !(1..=1800).contains(&timeout_seconds)
        || model.is_empty()
        || model.len() > 128
        || model.chars().any(char::is_whitespace)
    {
        return Err("invalid model, seed count or request timeout".into());
    }
    let (cases, structured) = mutations::prepare(baseline, max_sites)?;
    let mut requests = Vec::new();
    for site in structured["sites"].as_array().ok_or("missing sites")? {
        let parent = site["parent"].as_str().ok_or("missing parent")?;
        let case = cases
            .iter()
            .find(|c| c.id == parent && c.family == "seed")
            .ok_or("missing parent case")?;
        let spec = site_from(site)?;
        let (original, context) = Graph::parse(&case.bytes)?.prompt_context(&spec)?;
        for seed in 1..=seeds {
            let arms = if seed % 2 == 1 {
                ["minimal", "typed"]
            } else {
                ["typed", "minimal"]
            };
            for arm in arms {
                let prompt = prompt(&original, (arm == "typed").then_some(&context), spec.depth)?;
                requests.push(json!({"index":requests.len(),"parent":parent,"parent_sha256":sha256(&case.bytes),"site":site,"condition":arm,"seed":seed,"prompt_sha256":sha256(prompt.as_bytes()),"prompt":prompt,"format_schema":recipe_schema(spec.depth, 2)}));
            }
        }
    }
    let plan = json!({"schema":"arena-model-plan-v1","baseline_plan_sha256":structured["baseline_plan_sha256"],"baseline_index_sha256":structured["baseline_index_sha256"],"max_sites":max_sites,"seeds_per_site_per_condition":seeds,"model":model,"request_timeout_seconds":timeout_seconds,"representation":"scoped-core-recipe-v1","sampling":{"temperature":0.7,"top_p":0.9,"num_ctx":8192,"num_predict":512,"think":false,"format":"per-request JSON schema"},"requests":requests});
    Ok((
        cases
            .into_iter()
            .filter(|c| c.family != "mutation")
            .collect(),
        plan,
    ))
}

pub fn write_plan(
    baseline: &Path,
    max_sites: usize,
    seeds: u32,
    model: &str,
    timeout_seconds: u32,
    output: &Path,
) -> Result<Value> {
    let (_, plan) = prepare(baseline, max_sites, seeds, model, timeout_seconds)?;
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut file, &plan)?;
    file.persist_noclobber(output).map_err(|e| e.error)?;
    Ok(plan)
}

fn checked_plan(baseline: &Path, file: &Path) -> Result<(Vec<Input>, Value)> {
    let saved: Value = serde_json::from_slice(&fs::read(file)?)?;
    let (cases, fresh) = prepare(
        baseline,
        saved["max_sites"]
            .as_u64()
            .ok_or("missing site count")?
            .try_into()?,
        saved["seeds_per_site_per_condition"]
            .as_u64()
            .ok_or("missing seeds")?
            .try_into()?,
        saved["model"].as_str().ok_or("missing model")?,
        saved["request_timeout_seconds"]
            .as_u64()
            .ok_or("missing timeout")?
            .try_into()?,
    )?;
    if saved != fresh {
        return Err("model plan differs from the calibrated parents and frozen protocol".into());
    }
    Ok((cases, saved))
}

fn curl(path: &str, body: Option<&Value>, timeout: u64) -> Result<Value> {
    let mut command = Command::new("curl");
    command.args([
        "--silent",
        "--show-error",
        "--fail-with-body",
        "--max-filesize",
        "1048576",
        "--max-time",
        &timeout.to_string(),
    ]);
    let mut input = tempfile::tempfile()?;
    if let Some(body) = body {
        input.write_all(&serde_json::to_vec(body)?)?;
        input.rewind()?;
        command
            .args([
                "--header",
                "Content-Type: application/json",
                "--data-binary",
                "@-",
            ])
            .stdin(Stdio::from(input));
    }
    command.arg(format!("{ENDPOINT}{path}"));
    let start = Instant::now();
    match command.output() {
        Ok(out) => Ok(
            json!({"exit_code":out.status.code(),"success":out.status.success(),"stdout":String::from_utf8_lossy(&out.stdout),"stderr":String::from_utf8_lossy(&out.stderr),"seconds":start.elapsed().as_secs_f64()}),
        ),
        Err(error) => Ok(
            json!({"exit_code":null,"success":false,"stdout":"","stderr":error.to_string(),"seconds":start.elapsed().as_secs_f64()}),
        ),
    }
}

fn identity(model: &str) -> Result<Value> {
    let tags = curl("/api/tags", None, 10)?;
    if tags["success"] != true {
        return Err(format!("Ollama is unavailable: {}", tags["stderr"]).into());
    }
    let payload: Value =
        serde_json::from_str(tags["stdout"].as_str().ok_or("missing model list")?)?;
    let selected = payload["models"]
        .as_array()
        .ok_or("missing Ollama models")?
        .iter()
        .find(|row| row["name"] == model || row["model"] == model)
        .ok_or("requested model is not installed in Ollama")?;
    if selected["digest"].as_str().is_none_or(str::is_empty) {
        return Err("Ollama did not provide a model digest".into());
    }
    Ok(selected.clone())
}

fn api_request(plan: &Value, request: &Value) -> Value {
    let format = request
        .get("format_schema")
        .cloned()
        .unwrap_or_else(|| json!("json"));
    json!({"model":plan["model"],"prompt":request["prompt"],"stream":false,"format":format,"think":false,"options":{"temperature":0.7,"top_p":0.9,"num_ctx":8192,"num_predict":512,"seed":request["seed"]}})
}

pub fn sample(baseline: &Path, plan_file: &Path, output: &Path) -> Result<Value> {
    let (_, plan) = checked_plan(baseline, plan_file)?;
    let model = plan["model"].as_str().ok_or("missing model")?;
    let selected = identity(model)?;
    let version = curl("/api/version", None, 10)?;
    if version["success"] != true {
        return Err("cannot query Ollama version".into());
    }
    if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir(output)?;
    fs::create_dir(output.join("attempts"))?;
    fs::copy(plan_file, output.join("plan.json"))?;
    write_json(
        &output.join("manifest.json"),
        &json!({"schema":"arena-model-samples-v1","plan_sha256":sha256(&fs::read(plan_file)?),"model":selected,"ollama_version":version,"complete":false}),
    )?;
    let mut journal = Vec::new();
    write_json(&output.join("journal.json"), &journal)?;
    for request in plan["requests"].as_array().ok_or("missing requests")? {
        if identity(model)?["digest"] != selected["digest"] {
            return Err("Ollama model changed during collection".into());
        }
        let index = request["index"].as_u64().ok_or("missing request index")?;
        let filename = format!("{index:05}.json");
        let path = output.join("attempts").join(&filename);
        let api = api_request(&plan, request);
        let mut record = json!({"index":index,"request_sha256":sha256(&serde_json::to_vec(request)?),"api_request":api,"status":"started"});
        write_json(&path, &record)?;
        journal.push(json!({"file":filename,"sha256":sha256(&fs::read(&path)?)}));
        write_json(&output.join("journal.json"), &journal)?;
        record["transport"] = curl(
            "/api/generate",
            Some(&api),
            plan["request_timeout_seconds"].as_u64().unwrap(),
        )?;
        record["status"] = "completed".into();
        write_json(&path, &record)?;
        journal.last_mut().unwrap()["sha256"] = sha256(&fs::read(path)?).into();
        write_json(&output.join("journal.json"), &journal)?;
    }
    if identity(model)?["digest"] != selected["digest"] {
        return Err("Ollama model changed during collection".into());
    }
    let manifest = json!({"schema":"arena-model-samples-v1","plan_sha256":sha256(&fs::read(plan_file)?),"model":selected,"ollama_version":version,"complete":true,"journal_sha256":sha256(&fs::read(output.join("journal.json"))?)});
    write_json(&output.join("manifest.json"), &manifest)?;
    Ok(json!({"requests":journal.len(),"model_digest":manifest["model"]["digest"]}))
}

fn in_schema(value: &Value, scope: u32, nesting: u32) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    if object.len() != 1 {
        return false;
    }
    if value["original"] == true {
        return true;
    }
    if let Some(n) = value.get("bvar").and_then(Value::as_u64) {
        return n < u64::from(scope);
    }
    if nesting == 0 {
        return false;
    }
    for op in ["beta", "let"] {
        if let Some(child) = value.get(op) {
            return in_schema(child, scope, nesting - 1);
        }
    }
    value
        .get("app")
        .and_then(Value::as_array)
        .is_some_and(|args| {
            args.len() == 2 && args.iter().all(|a| in_schema(a, scope, nesting - 1))
        })
}

fn candidate(
    record: &Value,
    graph: &Graph,
    site: &Site,
) -> (String, Option<Value>, Option<Vec<u8>>) {
    if record["status"] != "completed" || record["transport"]["success"] != true {
        return ("request_failed".into(), None, None);
    }
    let Some(stdout) = record["transport"]["stdout"].as_str() else {
        return ("invalid_response".into(), None, None);
    };
    let Ok(response) = serde_json::from_str::<Value>(stdout) else {
        return ("invalid_response".into(), None, None);
    };
    if response["done"] != true {
        return ("invalid_response".into(), None, None);
    }
    if response["done_reason"] == "length" {
        return ("truncated".into(), None, None);
    }
    let Some(reply) = response["response"].as_str() else {
        return ("invalid_response".into(), None, None);
    };
    if reply.len() > 32768 {
        return ("out_of_bounds".into(), None, None);
    }
    let Ok(recipe) = serde_json::from_str::<Value>(reply) else {
        return ("invalid_recipe".into(), None, None);
    };
    if record["api_request"]["format"] != "json" && !in_schema(&recipe, site.depth, 2) {
        return ("invalid_or_out_of_scope".into(), Some(recipe), None);
    }
    match graph.clone().apply_recipe(site, &recipe) {
        Err(_) => ("invalid_or_out_of_scope".into(), Some(recipe), None),
        Ok(None) => ("unchanged".into(), Some(recipe), None),
        Ok(Some(bytes)) => ("candidate".into(), Some(recipe), Some(bytes)),
    }
}

pub fn evaluate(
    baseline: &Path,
    plan_file: &Path,
    samples: &Path,
    lean: &Path,
    nanoda: &Path,
    output: &Path,
    options: Options,
) -> Result<Value> {
    let (mut cases, plan) = checked_plan(baseline, plan_file)?;
    let plan_bytes = fs::read(plan_file)?;
    if fs::read(samples.join("plan.json"))? != plan_bytes {
        return Err("sample plan differs".into());
    }
    let manifest: Value = serde_json::from_slice(&fs::read(samples.join("manifest.json"))?)?;
    let journal_bytes = fs::read(samples.join("journal.json"))?;
    let journal: Vec<Value> = serde_json::from_slice(&journal_bytes)?;
    let requests = plan["requests"].as_array().ok_or("missing requests")?;
    if manifest["complete"] != true
        || manifest["schema"] != "arena-model-samples-v1"
        || manifest["plan_sha256"] != sha256(&plan_bytes)
        || manifest["journal_sha256"] != sha256(&journal_bytes)
        || manifest["model"]["digest"]
            .as_str()
            .is_none_or(str::is_empty)
        || (manifest["model"]["name"] != plan["model"]
            && manifest["model"]["model"] != plan["model"])
        || journal.len() != requests.len()
    {
        return Err("model sample archive is incomplete or changed".into());
    }
    let mut files = BTreeSet::new();
    for entry in fs::read_dir(samples.join("attempts"))? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            return Err("unexpected sample archive entry".into());
        }
        files.insert(
            entry
                .file_name()
                .into_string()
                .map_err(|_| "invalid sample filename")?,
        );
    }
    let expected: BTreeSet<_> = (0..requests.len())
        .map(|i| format!("{i:05}.json"))
        .collect();
    if files != expected {
        return Err("missing or extra sample records".into());
    }
    let mut seen: BTreeMap<_, _> = cases
        .iter()
        .map(|c| (sha256(&c.bytes), c.id.clone()))
        .collect();
    let mut attempts = Vec::new();
    for (index, (request, entry)) in requests.iter().zip(&journal).enumerate() {
        let name = format!("{index:05}.json");
        if entry["file"] != name {
            return Err("unexpected sample record".into());
        }
        let bytes = fs::read(samples.join("attempts").join(&name))?;
        if entry["sha256"] != sha256(&bytes) {
            return Err("changed sample record".into());
        }
        let record: Value = serde_json::from_slice(&bytes)?;
        if record["index"] != index
            || record["status"] != "completed"
            || record["request_sha256"] != sha256(&serde_json::to_vec(request)?)
            || record["api_request"] != api_request(&plan, request)
        {
            return Err("sample/request mismatch".into());
        }
        let parent_id = request["parent"].as_str().ok_or("missing parent")?;
        let parent = cases
            .iter()
            .find(|c| c.id == parent_id && c.family == "seed")
            .ok_or("missing model parent")?;
        let graph = Graph::parse(&parent.bytes)?;
        let site = site_from(&request["site"])?;
        let (mut disposition, recipe, child) = candidate(&record, &graph, &site);
        let mut row = json!({"index":index,"parent":parent_id,"condition":request["condition"],"seed":request["seed"],"disposition":disposition,"record":record,"recipe":recipe});
        if let Some(bytes) = child {
            let hash = sha256(&bytes);
            if let Some(previous) = seen.get(&hash) {
                row["sha256"] = hash.into();
                row["duplicate_of"] = previous.clone().into();
                disposition = "duplicate".into();
            } else {
                let id = format!("model-{index:05}");
                seen.insert(hash.clone(), id.clone());
                row["case"] = id.clone().into();
                row["sha256"] = hash.into();
                cases.push(Input { id, family:"mutation".into(), target:parent.target.clone(), bytes, expected:None, origin:json!({"kind":"model_local_core_edit","parent_case":parent_id,"parent_sha256":request["parent_sha256"],"site":request["site"],"recipe":recipe,"request_index":index}) });
                disposition = "evaluated".into();
            }
        }
        row["disposition"] = disposition.into();
        attempts.push(row);
    }
    let mut counts = BTreeMap::<String, usize>::new();
    for row in &attempts {
        *counts
            .entry(row["disposition"].as_str().unwrap().into())
            .or_default() += 1;
    }
    let provenance = json!({"study":"arena_model_mutations","model_requests":requests.len(),"sample_plan":plan,"sample_plan_sha256":sha256(&plan_bytes),"sample_manifest":manifest,"attempts":attempts,"dispositions":counts});
    study::run(lean, nanoda, output, &cases, options, provenance)
}

pub(crate) fn verify(output: &Path, plan: &Value) -> Result<()> {
    let provenance = &plan["provenance"];
    let requests = provenance["sample_plan"]["requests"]
        .as_array()
        .ok_or("missing model requests")?;
    let attempts = provenance["attempts"]
        .as_array()
        .ok_or("missing model attempts")?;
    let manifest = &provenance["sample_manifest"];
    if requests.len() != attempts.len()
        || plan["model_requests"] != requests.len()
        || manifest["schema"] != "arena-model-samples-v1"
        || manifest["complete"] != true
        || manifest["plan_sha256"] != provenance["sample_plan_sha256"]
        || manifest["model"]["digest"]
            .as_str()
            .is_none_or(str::is_empty)
    {
        return Err("incomplete model attempt ledger".into());
    }
    let cases = plan["cases"].as_array().ok_or("missing model cases")?;
    let mut seen = BTreeMap::new();
    for case in cases.iter().filter(|c| c["family"] != "mutation") {
        seen.insert(
            case["sha256"]
                .as_str()
                .ok_or("missing case hash")?
                .to_owned(),
            case["id"].as_str().ok_or("missing case id")?.to_owned(),
        );
    }
    let mut evaluated = BTreeSet::new();
    let mut counts = BTreeMap::<String, usize>::new();
    for (index, (request, attempt)) in requests.iter().zip(attempts).enumerate() {
        if request["index"] != index
            || attempt["index"] != index
            || attempt["record"]["index"] != index
            || attempt["parent"] != request["parent"]
            || attempt["condition"] != request["condition"]
            || attempt["seed"] != request["seed"]
            || request["site"]["parent"] != request["parent"]
            || request["prompt_sha256"]
                != sha256(
                    request["prompt"]
                        .as_str()
                        .ok_or("missing prompt")?
                        .as_bytes(),
                )
            || attempt["record"]["status"] != "completed"
            || attempt["record"]["request_sha256"] != sha256(&serde_json::to_vec(request)?)
            || attempt["record"]["api_request"] != api_request(&provenance["sample_plan"], request)
        {
            return Err("model request binding mismatch".into());
        }
        let parent = request["parent"].as_str().ok_or("missing model parent")?;
        if !parent
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err("invalid model parent".into());
        }
        let bytes = fs::read(output.join("cases").join(parent).join("input.ndjson"))?;
        if request["parent_sha256"] != sha256(&bytes) {
            return Err("changed model parent".into());
        }
        let site = site_from(&request["site"])?;
        let (mut disposition, recipe, child) =
            candidate(&attempt["record"], &Graph::parse(&bytes)?, &site);
        if attempt["recipe"] != json!(recipe) {
            return Err("model recipe differs from response".into());
        }
        if let Some(child) = child {
            let hash = sha256(&child);
            if let Some(previous) = seen.get(&hash) {
                if attempt["sha256"] != hash || attempt["duplicate_of"] != *previous {
                    return Err("model duplicate binding mismatch".into());
                }
                disposition = "duplicate".into();
            } else {
                disposition = "evaluated".into();
                let id = format!("model-{index:05}");
                seen.insert(hash.clone(), id.clone());
                let case = cases
                    .iter()
                    .find(|c| c["id"] == id)
                    .ok_or("missing model mutation")?;
                if attempt["case"] != id
                    || attempt["sha256"] != hash
                    || case["sha256"] != hash
                    || case["family"] != "mutation"
                    || !case["expected"].is_null()
                    || case["origin"]["parent_case"] != parent
                    || case["origin"]["parent_sha256"] != request["parent_sha256"]
                    || case["origin"]["site"] != request["site"]
                    || case["origin"]["request_index"] != index
                    || case["origin"]["recipe"] != json!(recipe)
                {
                    return Err("model mutation differs from response".into());
                }
                evaluated.insert(id);
            }
        }
        if attempt["disposition"] != disposition {
            return Err("model disposition differs from response".into());
        }
        *counts.entry(disposition).or_default() += 1;
    }
    if provenance["dispositions"] != json!(counts)
        || cases
            .iter()
            .filter(|c| c["family"] == "mutation")
            .any(|c| c["id"].as_str().is_none_or(|id| !evaluated.contains(id)))
    {
        return Err("model mutation ledger mismatch".into());
    }
    Ok(())
}
