//! 按原输入序号对齐引擎结果；相同名字不合并，辅助转换不冒充最终评分。

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::model;

pub(super) fn failure(code: &str) -> Value {
    json!({"code":code,"params":{}})
}

pub(super) struct Entry {
    pub id: Uuid,
    pub engine: String,
    pub operation: String,
    pub indexes: Option<Vec<usize>>,
    pub metric: Option<String>,
    pub outcome: Result<Value, Value>,
}

#[derive(Default)]
pub(super) struct Summary {
    pub calls: Vec<Entry>,
    pub errors: Vec<Value>,
}

#[derive(Default, Serialize)]
struct Engine {
    state: &'static str,
    scores: BTreeMap<String, f64>,
    values: Vec<Value>,
    call_ids: Vec<Uuid>,
    errors: Vec<Value>,
}

impl Engine {
    fn add(&mut self, call: &Entry, offset: usize) {
        self.call_ids.push(call.id);
        let output = match &call.outcome {
            Ok(value) => value,
            Err(err) => {
                self.errors.push(err.clone());
                return;
            }
        };
        let value = match output["items"].as_array() {
            Some(values) => match values.get(offset) {
                Some(v) => v,
                None => {
                    self.errors.push(failure("result_count_mismatch"));
                    return;
                }
            },
            None => output,
        };
        if !value["error"].is_null() {
            self.errors.push(value["error"].clone());
            return;
        }
        if let Some(scores) = value["scores"].as_object() {
            for (key, score) in scores {
                if let Some(score) = score.as_f64() {
                    self.scores.insert(key.clone(), score);
                }
            }
        }
        if output["kind"] == "score"
            && let Some(metric) = &call.metric
            && let Some(total) = output["score_accumulated"].as_f64()
            && let Some(rounds) = output["rounds_completed"].as_f64().filter(|n| *n > 0.0)
        {
            self.scores.insert(metric.clone(), total * 10000.0 / rounds);
        }
        self.values.push(value.clone());
    }
}

fn status(success: bool, failed: bool) -> &'static str {
    match (success, failed) {
        (true, true) => "partial",
        (false, true) => "failed",
        (_, false) => "succeeded",
    }
}

fn expected(cmd: &str, compare: bool) -> &'static [&'static str] {
    if model::local(cmd) {
        &["rust"]
    } else if model::pair(cmd) || matches!(cmd, "/namer-todiy" | "/namer-cqp" | "/namer-cqd") {
        &["tswn"]
    } else if compare {
        &["md5", "tswn"]
    } else {
        &["md5"]
    }
}

fn comparison(engines: &BTreeMap<&str, Engine>) -> Value {
    let mut diff = json!({});
    if let (Some(md5), Some(tswn)) = (engines.get("md5"), engines.get("tswn")) {
        for (metric, value) in &md5.scores {
            if let Some(other) = tswn.scores.get(metric) {
                let delta = value - other;
                diff[metric] = json!({"signed_difference":delta,"absolute_difference":delta.abs()});
            }
        }
    }
    diff
}

impl Summary {
    pub fn finish(mut self, input: &Value, success: bool) -> (&'static str, Value) {
        let cmd = input["command"].as_str().unwrap_or_default();
        let size = input["groups"].as_array().map_or(0, Vec::len);
        if self.errors.is_empty() && cmd != "/namer-help" {
            if size == 0 {
                self.errors.push(failure("empty_input"));
            } else if self.calls.is_empty() {
                self.errors.push(failure("no_result"));
            }
        }
        if !success && self.errors.is_empty() {
            self.errors.push(failure("request_failed"));
        }
        let mut groups: Vec<BTreeMap<&str, Engine>> = (0..size).map(|_| BTreeMap::new()).collect();
        let mut any_failure = !self.errors.is_empty();
        let mut any_success = false;
        for call in &self.calls {
            any_failure |= call.outcome.is_err();
            if call.operation == "to-diy" && cmd != "/namer-todiy" {
                continue;
            }
            let count = call.indexes.as_ref().map_or(size, Vec::len);
            for offset in 0..count {
                let index = call
                    .indexes
                    .as_ref()
                    .map_or(offset, |indexes| indexes[offset]);
                if let Some(engines) = groups.get_mut(index) {
                    engines.entry(&call.engine).or_default().add(call, offset);
                } else {
                    any_failure = true;
                }
            }
        }
        let expected = expected(cmd, input["settings"]["tswn_compare"] == true);
        let mut items = Vec::with_capacity(size);
        for (index, mut engines) in groups.into_iter().enumerate() {
            for &name in expected {
                if !engines.contains_key(name) {
                    let optional = name == "tswn" && expected.len() > 1 && self.errors.is_empty();
                    let errors = if self.errors.is_empty() {
                        vec![failure("engine_not_run")]
                    } else {
                        self.errors.clone()
                    };
                    engines.insert(
                        name,
                        Engine {
                            state: if optional { "skipped" } else { "failed" },
                            errors,
                            ..Engine::default()
                        },
                    );
                }
            }
            if cmd == "/namer-pf"
                && let Some(md5) = engines.get_mut("md5")
            {
                let sum: Option<f64> = ["pp", "pd", "qp", "qd"]
                    .iter()
                    .map(|&k| md5.scores.get(k).copied())
                    .sum();
                if let Some(sum) = sum {
                    md5.scores.insert("sum".to_owned(), sum);
                }
            }
            let mut ok = false;
            let mut failed = false;
            for engine in engines.values_mut() {
                if engine.state == "skipped" {
                    continue;
                }
                engine.state = status(!engine.values.is_empty(), !engine.errors.is_empty());
                ok |= !engine.values.is_empty();
                failed |= !engine.errors.is_empty();
            }
            any_success |= ok;
            any_failure |= failed;
            items.push(json!({"input_index":index,"engines":engines,"comparison":comparison(&engines),"state":status(ok,failed)}));
        }
        (
            status(any_success, any_failure),
            json!({"version":1,"command":cmd,"items":items,"errors":self.errors}),
        )
    }
}
