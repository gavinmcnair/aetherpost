// The `pm` object of Aetherpost scripts: the part of Postman's API that scripts use most.
// The host sets __input (JSON text) and the functions __send and __fill, then reads the result.
(function () {
  const S = JSON.parse(__input);
  const tests = [];
  const logs = [];
  const text = (v) => (typeof v === 'string' ? v : v === undefined ? 'undefined' : (() => { try { return JSON.stringify(v); } catch (e) { return String(v); } })());
  const log = (...a) => { logs.push(a.map(text).join(' ')); };
  globalThis.console = { log, info: log, warn: log, error: log, debug: log };

  const B64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  globalThis.btoa = (s) => {
    s = String(s); let o = '';
    for (let i = 0; i < s.length; i += 3) {
      const a = s.charCodeAt(i), b = s.charCodeAt(i + 1), c = s.charCodeAt(i + 2);
      const n = (a << 16) | ((b || 0) << 8) | (c || 0);
      o += B64[(n >> 18) & 63] + B64[(n >> 12) & 63] + (i + 1 < s.length ? B64[(n >> 6) & 63] : '=') + (i + 2 < s.length ? B64[n & 63] : '=');
    }
    return o;
  };
  globalThis.atob = (s) => {
    s = String(s).replace(/=+$/, ''); let o = '', bits = 0, n = 0;
    for (const ch of s) { n = (n << 6) | B64.indexOf(ch); bits += 6; if (bits >= 8) { bits -= 8; o += String.fromCharCode((n >> bits) & 255); } }
    return o;
  };

  // ---- variables
  const scope = S.scope;
  const kind = (obj) => ({
    get: (k) => obj[k],
    set: (k, v) => { obj[k] = typeof v === 'string' ? v : text(v); },
    unset: (k) => { delete obj[k]; },
    has: (k) => k in obj,
    clear: () => { for (const k of Object.keys(obj)) delete obj[k]; },
    toObject: () => Object.assign({}, obj),
  });
  const lookup = (k) => [scope.locals, scope.environment, scope.collection, scope.globals].map((o) => o[k]).find((v) => v !== undefined);
  const dynamic = {
    $guid: () => 'xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx'.replace(/[xy]/g, (c) => { const r = (Math.random() * 16) | 0; return (c === 'x' ? r : (r & 3) | 8).toString(16); }),
    $timestamp: () => String(Math.floor(Date.now() / 1000)),
    $isoTimestamp: () => new Date().toISOString(),
    $randomInt: () => String(Math.floor(Math.random() * 1001)),
  };
  const replaceIn = (str) => String(str).replace(/\{\{\s*([^{}\s]+)\s*\}\}/g, (m, k) => (k in dynamic ? dynamic[k]() : lookup(k) !== undefined ? lookup(k) : m));
  const variables = Object.assign(kind(scope.locals), { get: lookup, has: (k) => lookup(k) !== undefined, replaceIn });

  // ---- headers
  const headerList = (list) => ({
    get: (n) => { const h = list.find(([k]) => k.toLowerCase() === String(n).toLowerCase()); return h ? h[1] : undefined; },
    has: (n) => list.some(([k]) => k.toLowerCase() === String(n).toLowerCase()),
    add: (h) => { list.push([h.key, String(h.value)]); },
    upsert: (h) => { const i = list.findIndex(([k]) => k.toLowerCase() === String(h.key).toLowerCase()); if (i >= 0) list[i][1] = String(h.value); else list.push([h.key, String(h.value)]); },
    remove: (n) => { for (let i = list.length - 1; i >= 0; i--) if (list[i][0].toLowerCase() === String(n).toLowerCase()) list.splice(i, 1); },
    toObject: () => Object.fromEntries(list),
    all: () => list.map(([key, value]) => ({ key, value })),
  });

  // ---- expect: the usual chai chains
  class AssertionError extends Error { constructor(m) { super(m); this.name = 'AssertionError'; } }
  const deepEqual = (a, b) => {
    if (a === b) return true;
    if (typeof a !== 'object' || typeof b !== 'object' || a === null || b === null) return a !== a && b !== b;
    if (Array.isArray(a) !== Array.isArray(b)) return false;
    const ka = Object.keys(a), kb = Object.keys(b);
    return ka.length === kb.length && ka.every((k) => deepEqual(a[k], b[k]));
  };
  const typeOf = (v) => (v === null ? 'null' : Array.isArray(v) ? 'array' : typeof v);
  class Assertion {
    constructor(v, neg, deep) { this.v = v; this.neg = !!neg; this.isDeep = !!deep; }
    check(ok, ifTrue, ifFalse) { if (ok === this.neg) throw new AssertionError(this.neg ? ifFalse : ifTrue); return this; }
  }
  for (const w of ['to', 'be', 'been', 'is', 'that', 'which', 'and', 'has', 'have', 'with', 'at', 'of', 'same', 'but', 'does', 'still', 'also', 'a_']) {
    Object.defineProperty(Assertion.prototype, w, { get() { return this; } });
  }
  Object.defineProperty(Assertion.prototype, 'not', { get() { return new Assertion(this.v, !this.neg, this.isDeep); } });
  Object.defineProperty(Assertion.prototype, 'deep', { get() { return new Assertion(this.v, this.neg, true); } });
  const flag = (name, test, say) => Object.defineProperty(Assertion.prototype, name, { get() { return this.check(test(this.v), `expected ${text(this.v)} to be ${say}`, `expected ${text(this.v)} not to be ${say}`); } });
  flag('ok', (v) => !!v, 'truthy');
  flag('true', (v) => v === true, 'true');
  flag('false', (v) => v === false, 'false');
  flag('null', (v) => v === null, 'null');
  flag('undefined', (v) => v === undefined, 'undefined');
  flag('exist', (v) => v !== null && v !== undefined, 'present');
  flag('empty', (v) => (v && typeof v === 'object' && !Array.isArray(v) ? Object.keys(v).length === 0 : !v || v.length === 0), 'empty');
  flag('NaN', (v) => v !== v, 'NaN');
  const method = (names, fn) => { for (const n of names) Assertion.prototype[n] = fn; };
  method(['equal', 'equals', 'eq'], function (x) { const ok = this.isDeep ? deepEqual(this.v, x) : this.v === x; return this.check(ok, `expected ${text(this.v)} to equal ${text(x)}`, `expected ${text(this.v)} not to equal ${text(x)}`); });
  method(['eql', 'eqls'], function (x) { return this.check(deepEqual(this.v, x), `expected ${text(this.v)} to deeply equal ${text(x)}`, `expected ${text(this.v)} not to deeply equal ${text(x)}`); });
  method(['above', 'greaterThan', 'gt'], function (x) { return this.check(this.v > x, `expected ${text(this.v)} to be above ${x}`, `expected ${text(this.v)} not to be above ${x}`); });
  method(['below', 'lessThan', 'lt'], function (x) { return this.check(this.v < x, `expected ${text(this.v)} to be below ${x}`, `expected ${text(this.v)} not to be below ${x}`); });
  method(['least', 'gte'], function (x) { return this.check(this.v >= x, `expected ${text(this.v)} to be at least ${x}`, `expected ${text(this.v)} to be below ${x}`); });
  method(['most', 'lte'], function (x) { return this.check(this.v <= x, `expected ${text(this.v)} to be at most ${x}`, `expected ${text(this.v)} to be above ${x}`); });
  method(['within'], function (a, b) { return this.check(this.v >= a && this.v <= b, `expected ${text(this.v)} to be within ${a}..${b}`, `expected ${text(this.v)} not to be within ${a}..${b}`); });
  method(['a', 'an'], function (t) { return this.check(typeOf(this.v) === t, `expected ${text(this.v)} to be a ${t}`, `expected ${text(this.v)} not to be a ${t}`); });
  method(['include', 'includes', 'contain', 'contains'], function (x) {
    const v = this.v;
    const ok = typeof v === 'string' ? v.includes(x) : Array.isArray(v) ? v.some((e) => (this.isDeep ? deepEqual(e, x) : e === x)) : v && typeof v === 'object' ? Object.keys(x).every((k) => deepEqual(v[k], x[k])) : false;
    return this.check(ok, `expected ${text(v)} to include ${text(x)}`, `expected ${text(v)} not to include ${text(x)}`);
  });
  method(['property'], function (name, val) {
    const has = this.v !== null && this.v !== undefined && name in Object(this.v);
    if (arguments.length > 1) return this.check(has && deepEqual(this.v[name], val), `expected ${text(this.v)} to have property ${name} of ${text(val)}`, `expected ${text(this.v)} not to have property ${name} of ${text(val)}`);
    return this.check(has, `expected ${text(this.v)} to have property ${name}`, `expected ${text(this.v)} not to have property ${name}`);
  });
  method(['lengthOf', 'length', 'lengthOf'], function (n) { return this.check(this.v != null && this.v.length === n, `expected length ${this.v && this.v.length} to be ${n}`, `expected length not to be ${n}`); });
  method(['match'], function (re) { return this.check(re.test(this.v), `expected ${text(this.v)} to match ${re}`, `expected ${text(this.v)} not to match ${re}`); });
  method(['string'], function (s) { return this.check(typeof this.v === 'string' && this.v.includes(s), `expected ${text(this.v)} to contain ${text(s)}`, `expected ${text(this.v)} not to contain ${text(s)}`); });
  method(['oneOf'], function (list) { return this.check(list.includes(this.v), `expected ${text(this.v)} to be one of ${text(list)}`, `expected ${text(this.v)} not to be one of ${text(list)}`); });
  method(['keys', 'key'], function (...k) { const keys = Object.keys(this.v || {}); const want = k.flat(); return this.check(want.length === keys.length && want.every((x) => keys.includes(x)), `expected keys ${text(keys)} to be ${text(want)}`, `expected keys not to be ${text(want)}`); });
  method(['members'], function (m) { return this.check(Array.isArray(this.v) && this.v.length === m.length && m.every((x) => this.v.includes(x)), `expected ${text(this.v)} to have members ${text(m)}`, `expected ${text(this.v)} not to have members ${text(m)}`); });
  method(['satisfy'], function (f) { return this.check(!!f(this.v), `expected ${text(this.v)} to satisfy the check`, `expected ${text(this.v)} not to satisfy the check`); });
  method(['throw'], function () { let threw = false; try { this.v(); } catch (e) { threw = true; } return this.check(threw, 'expected the function to throw', 'expected the function not to throw'); });

  // ---- the response
  const response = (r) => {
    const headers = headerList(r.headers);
    const out = {
      code: r.code, status: r.status, headers, responseTime: r.time, responseSize: r.body.length,
      text: () => r.body,
      json: () => JSON.parse(r.body),
      size: () => ({ body: r.body.length, header: 0, total: r.body.length }),
    };
    const a = (v) => new Assertion(v);
    out.to = {
      have: {
        status: (c) => { const ok = typeof c === 'number' ? r.code === c : r.status === c; if (!ok) throw new AssertionError(`expected response to have status ${c} but got ${r.code} ${r.status}`); },
        header: (n, v) => { const got = headers.get(n); if (got === undefined || (v !== undefined && got !== v)) throw new AssertionError(`expected response to have header ${n}${v !== undefined ? ' of ' + v : ''}`); },
        body: (s) => { if (s === undefined ? !r.body : !r.body.includes(s)) throw new AssertionError(`expected response to have a body${s !== undefined ? ' with ' + s : ''}`); },
        jsonBody: (k) => { const j = JSON.parse(r.body); if (k !== undefined && !(k in j)) throw new AssertionError(`expected the JSON body to have ${k}`); },
      },
      be: {
        get ok() { if (r.code < 200 || r.code >= 300) throw new AssertionError(`expected status 2xx but got ${r.code}`); return true; },
        get success() { return this.ok; },
        get error() { if (r.code < 400) throw new AssertionError(`expected an error status but got ${r.code}`); return true; },
        get clientError() { if (r.code < 400 || r.code >= 500) throw new AssertionError(`expected a 4xx status but got ${r.code}`); return true; },
        get serverError() { if (r.code < 500) throw new AssertionError(`expected a 5xx status but got ${r.code}`); return true; },
        get json() { try { JSON.parse(r.body); } catch (e) { throw new AssertionError('expected the body to be JSON'); } return true; },
      },
    };
    out.a = a;
    return out;
  };

  // ---- the request
  const req = S.request;
  const request = {
    get method() { return req.method; }, set method(v) { req.method = String(v); },
    get url() { return req.url; }, set url(v) { req.url = String(v); },
    headers: headerList(req.headers),
    body: { get raw() { return req.body; }, set raw(v) { req.body = String(v); }, mode: 'raw', toString: () => req.body },
  };

  const record = (name, fn) => {
    const t = { name, passed: true, error: null };
    tests.push(t);
    const fail = (e) => { t.passed = false; t.error = e && e.message ? e.message : String(e); };
    try {
      const r = fn();
      if (r && typeof r.then === 'function') r.then(() => {}, fail);
    } catch (e) { fail(e); }
  };

  const sendRequest = (spec, cb) => {
    const o = typeof spec === 'string' ? { url: spec } : spec;
    const headers = Array.isArray(o.header) ? o.header.map((h) => [h.key, String(h.value)]) : Object.entries(o.header || {}).map(([k, v]) => [k, String(v)]);
    const body = o.body && o.body.raw !== undefined ? o.body.raw : typeof o.body === 'string' ? o.body : '';
    const r = JSON.parse(__send(JSON.stringify({ method: (o.method || 'GET').toUpperCase(), url: replaceIn(o.url), headers, body })));
    if (r.error) { if (cb) cb(new Error(r.error), undefined); return; }
    if (cb) cb(null, response(r));
  };

  globalThis.pm = {
    info: { eventName: S.event, requestName: S.name },
    environment: kind(scope.environment),
    globals: kind(scope.globals),
    collectionVariables: kind(scope.collection),
    variables,
    request,
    response: S.response ? response(S.response) : undefined,
    test: record,
    expect: (v) => new Assertion(v),
    sendRequest,
    setNextRequest: (n) => { S.next = n === null ? '' : String(n); },
  };
  pm.test.skip = (name) => { tests.push({ name, passed: true, error: null, skipped: true }); };
  globalThis.postman = { setNextRequest: pm.setNextRequest, setEnvironmentVariable: (k, v) => pm.environment.set(k, v), getEnvironmentVariable: (k) => pm.environment.get(k), setGlobalVariable: (k, v) => pm.globals.set(k, v), getGlobalVariable: (k) => pm.globals.get(k) };
  globalThis.tests = {};
  globalThis.responseBody = S.response ? S.response.body : '';
  globalThis.__finish = () => JSON.stringify({ request: S.request, scope: S.scope, tests, logs, next: S.next === undefined ? null : S.next, error: globalThis.__error || null });
})();
