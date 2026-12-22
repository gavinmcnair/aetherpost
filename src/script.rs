//! Scripts: JavaScript run by an embedded QuickJS before a request is sent and on its response.
//! The script sees `pm`, the part of Postman's API that scripts use: variables, the request and
//! the response, `pm.test`, `pm.expect` and `pm.sendRequest`.
//!
//! Nothing but `pm` and `console` is in reach: no files, no processes, no modules. A script that
//! runs for more than ten seconds or uses more than 64 MiB is stopped.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use rquickjs::{Context, Function, Runtime};
use serde::{Deserialize, Serialize};

use crate::variables::Variables;

const PRELUDE: &str = include_str!("prelude.js");
const TIME_LIMIT: Duration = Duration::from_secs(10);
const MEMORY_LIMIT: usize = 64 << 20;

/// The variables a script can read and write, by where they live
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Scope {
    pub environment: BTreeMap<String, String>,
    pub globals: BTreeMap<String, String>,
    pub collection: BTreeMap<String, String>,
    /// Kept for one run only
    pub locals: BTreeMap<String, String>,
}

impl Scope {
    /// Every variable in one list. The nearer scope wins: locals, environment, collection, globals.
    pub fn variables(&self) -> Variables {
        let mut all = self.globals.clone();
        all.extend(self.collection.clone());
        all.extend(self.environment.clone());
        all.extend(self.locals.clone());
        Variables::new(all)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ScriptRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ScriptResponse {
    pub code: u16,
    pub status: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
    /// Milliseconds
    pub time: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct TestResult {
    pub name: String,
    pub passed: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Outcome {
    pub request: ScriptRequest,
    pub scope: Scope,
    pub tests: Vec<TestResult>,
    pub logs: Vec<String>,
    /// Set when the script itself failed
    pub error: Option<String>,
    /// From `pm.setNextRequest`: the name to run next; empty to stop
    pub next: Option<String>,
}

#[derive(Serialize)]
struct Input<'a> {
    event: &'a str,
    name: &'a str,
    request: &'a ScriptRequest,
    response: Option<&'a ScriptResponse>,
    scope: &'a Scope,
}

/// Runs the script. `event` is `prerequest` or `test`. `send` carries out `pm.sendRequest`: it
/// takes `{method, url, headers, body}` as JSON text and answers with a response as JSON text, or
/// `{"error": "…"}`.
pub fn run(source: &str, event: &str, name: &str, request: &ScriptRequest, response: Option<&ScriptResponse>, scope: &Scope, send: Rc<dyn Fn(&str) -> String>) -> Outcome {
    let unchanged = |error: Option<String>| Outcome { request: request.clone(), scope: scope.clone(), error, ..Default::default() };
    if source.trim().is_empty() {
        return unchanged(None);
    }
    let input = match serde_json::to_string(&Input { event, name, request, response, scope }) {
        Ok(s) => s,
        Err(e) => return unchanged(Some(e.to_string())),
    };
    let (Ok(rt), deadline) = (Runtime::new(), Instant::now() + TIME_LIMIT) else { return unchanged(Some("The script engine did not start".into())) };
    rt.set_memory_limit(MEMORY_LIMIT);
    rt.set_interrupt_handler(Some(Box::new(move || Instant::now() > deadline)));
    let Ok(context) = Context::full(&rt) else { return unchanged(Some("The script engine did not start".into())) };
    let result: Result<String, String> = context.with(|ctx| {
        let fail = |e: rquickjs::Error, ctx: &rquickjs::Ctx| match e {
            rquickjs::Error::Exception => {
                let e = ctx.catch();
                e.as_object().and_then(|o| o.get::<_, String>("message").ok()).unwrap_or_else(|| format!("{e:?}"))
            }
            other => other.to_string(),
        };
        let globals = ctx.globals();
        globals.set("__input", input).map_err(|e| fail(e, &ctx))?;
        globals.set("__send", Function::new(ctx.clone(), move |request: String| send(&request)).map_err(|e| fail(e, &ctx))?).map_err(|e| fail(e, &ctx))?;
        ctx.eval::<(), _>(PRELUDE).map_err(|e| fail(e, &ctx))?;
        // the script runs in a try/catch of its own so that its mistakes are reported, not thrown
        let wrapper = "try { (0, eval)(__source); } catch (e) { globalThis.__error = (e && e.name && e.name !== 'Error' ? e.name + ': ' : '') + (e && e.message ? e.message : String(e)); }";
        globals.set("__source", source).map_err(|e| fail(e, &ctx))?;
        let ran = ctx.eval::<(), _>(wrapper);
        // promises settle here: tests written with async functions
        while ctx.execute_pending_job() {}
        if let Err(e) = ran {
            let message = fail(e, &ctx);
            return Err(if Instant::now() > deadline { format!("The script ran for more than {} seconds and was stopped", TIME_LIMIT.as_secs()) } else { message });
        }
        ctx.eval::<String, _>("__finish()").map_err(|e| fail(e, &ctx))
    });
    match result {
        Ok(json) => match serde_json::from_str::<Outcome>(&json) {
            Ok(mut o) => {
                // a script may have emptied the headers or set the name to nothing: keep what it left
                if o.request.method.is_empty() {
                    o.request.method = request.method.clone();
                }
                o
            }
            Err(e) => unchanged(Some(format!("The script left unreadable state: {e}"))),
        },
        Err(e) => unchanged(Some(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req() -> ScriptRequest {
        ScriptRequest { method: "GET".into(), url: "https://x.test/a".into(), headers: vec![("Accept".into(), "*/*".into())], body: String::new() }
    }

    fn res(code: u16, body: &str) -> ScriptResponse {
        ScriptResponse { code, status: "OK".into(), headers: vec![("Content-Type".into(), "application/json".into())], body: body.into(), time: 12 }
    }

    fn no_send(_: &str) -> String {
        r#"{"error":"no network in this test"}"#.into()
    }

    fn go(source: &str, event: &str, response: Option<&ScriptResponse>, scope: &Scope) -> Outcome {
        run(source, event, "A", &req(), response, scope, Rc::new(no_send))
    }

    #[test]
    fn a_prerequest_script_changes_variables_and_the_request() {
        let mut scope = Scope::default();
        scope.environment.insert("base".into(), "https://api.test".into());
        let o = go(
            "pm.variables.set('id', 42); pm.environment.set('seen', pm.environment.get('base') + '!');
             pm.request.headers.upsert({key: 'X-Id', value: pm.variables.get('id')});
             pm.request.url = pm.variables.replaceIn('{{base}}/items/{{id}}'); console.log('hi', {a: 1});",
            "prerequest",
            None,
            &scope,
        );
        assert_eq!(o.error, None);
        assert_eq!(o.request.url, "https://api.test/items/42");
        assert!(o.request.headers.contains(&("X-Id".into(), "42".into())));
        assert_eq!(o.scope.locals["id"], "42");
        assert_eq!(o.scope.environment["seen"], "https://api.test!");
        assert_eq!(o.logs, vec![r#"hi {"a":1}"#]);
    }

    #[test]
    fn tests_pass_and_fail_with_a_reason() {
        let r = res(200, r#"{"name":"x","items":[1,2,3]}"#);
        let o = go(
            "pm.test('status', () => pm.response.to.have.status(200));
             pm.test('json', () => { const j = pm.response.json(); pm.expect(j.items).to.have.lengthOf(3); pm.expect(j).to.have.property('name', 'x'); });
             pm.test('wrong', () => pm.expect(pm.response.code).to.equal(404));
             pm.test('negated', () => pm.expect('abc').to.not.include('z'));
             pm.test('header', () => pm.expect(pm.response.headers.get('content-type')).to.include('json'));
             pm.test('time', () => pm.expect(pm.response.responseTime).to.be.below(100));
             pm.test('throws', () => { throw new Error('boom'); });",
            "test",
            Some(&r),
            &Scope::default(),
        );
        assert_eq!(o.error, None);
        let by: Vec<(&str, bool)> = o.tests.iter().map(|t| (t.name.as_str(), t.passed)).collect();
        assert_eq!(by, vec![("status", true), ("json", true), ("wrong", false), ("negated", true), ("header", true), ("time", true), ("throws", false)]);
        assert_eq!(o.tests[2].error.as_deref(), Some("expected 200 to equal 404"));
        assert_eq!(o.tests[6].error.as_deref(), Some("boom"));
    }

    #[test]
    fn async_tests_settle() {
        let o = go("pm.test('later', async () => { await Promise.resolve(); pm.expect(1).to.equal(2); });", "test", Some(&res(200, "")), &Scope::default());
        assert_eq!(o.tests.len(), 1);
        assert!(!o.tests[0].passed);
    }

    #[test]
    fn script_mistakes_are_reported_not_thrown() {
        let o = go("pm.variables.set('a', 1); nope();", "prerequest", None, &Scope::default());
        assert!(o.error.as_deref().unwrap().contains("nope"), "{:?}", o.error);
        // what ran before the mistake is kept
        assert_eq!(o.scope.locals["a"], "1");
        let o = go("let = = ;", "prerequest", None, &Scope::default());
        assert!(o.error.is_some());
    }

    #[test]
    fn a_runaway_script_is_stopped() {
        let began = Instant::now();
        let o = go("while (true) {}", "prerequest", None, &Scope::default());
        assert!(o.error.unwrap().contains("stopped"));
        assert!(began.elapsed() < Duration::from_secs(15));
    }

    #[test]
    fn scripts_cannot_reach_the_machine() {
        let o = go("pm.variables.set('f', typeof require + typeof process + typeof std + typeof os + typeof fetch);", "prerequest", None, &Scope::default());
        assert_eq!(o.scope.locals["f"], "undefinedundefinedundefinedundefinedundefined");
    }

    #[test]
    fn send_request_goes_through_the_host() {
        let send = |request: &str| {
            let v: serde_json::Value = serde_json::from_str(request).unwrap();
            assert_eq!(v["url"], "https://x.test/token");
            assert_eq!(v["method"], "POST");
            r#"{"code":200,"status":"OK","headers":[],"body":"{\"token\":\"abc\"}","time":3}"#.to_string()
        };
        let mut scope = Scope::default();
        scope.environment.insert("host".into(), "https://x.test".into());
        let o = run(
            "pm.sendRequest({url: '{{host}}/token', method: 'post', header: {A: 'b'}, body: {mode: 'raw', raw: '{}'}}, (err, res) => { pm.environment.set('token', res.json().token); });",
            "prerequest",
            "A",
            &req(),
            None,
            &scope,
            Rc::new(send),
        );
        assert_eq!(o.error, None);
        assert_eq!(o.scope.environment["token"], "abc");
    }

    #[test]
    fn next_request_and_scope_precedence() {
        let mut scope = Scope::default();
        scope.globals.insert("v".into(), "g".into());
        scope.environment.insert("v".into(), "e".into());
        let o = go("pm.variables.set('r', pm.variables.get('v')); pm.setNextRequest('Other');", "test", Some(&res(200, "")), &scope);
        assert_eq!(o.scope.locals["r"], "e");
        assert_eq!(o.next.as_deref(), Some("Other"));
        assert_eq!(scope.variables().fill("{{v}}").0, "e");
    }
}
