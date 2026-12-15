/*
 * QuickJS-NG WASM PTC Guest (ADR-0014).
 *
 * Compiles as a minimal WASI reactor module (no filesystem, network, or env
 * access) exporting `ptc_alloc`, `ptc_free`, and `ptc_eval`.
 *
 * Host imports under `"env"`:
 *   - `host_start_tool(tool_ptr, tool_len, args_ptr, args_len) -> i32`
 *       Non-blocking start of an async tool call. Returns handle >= 1, or a
 *       negative error code (-10 = not allowed, -11 = tool limit, -12 = error).
 *   - `host_poll_tools(out_ptr_ptr, out_len_ptr) -> i32`
 *       Blocks until >= 1 in-flight host tool call settles, allocates a JSON
 *       buffer in guest memory via `ptc_alloc`, writes pointer/length to the
 *       out params, and returns settled count (>= 1), 0 if none pending, or < 0.
 */

#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <stdio.h>
#include "quickjs.h"

__attribute__((import_module("env"), import_name("host_start_tool")))
extern int32_t host_start_tool(int32_t tool_ptr, int32_t tool_len, int32_t args_ptr, int32_t args_len);

__attribute__((import_module("env"), import_name("host_poll_tools")))
extern int32_t host_poll_tools(int32_t out_ptr_ptr, int32_t out_len_ptr);

__attribute__((export_name("ptc_alloc")))
int32_t ptc_alloc(int32_t size) {
    if (size <= 0) {
        size = 1;
    }
    void *p = calloc(1, (size_t)size + 1);
    return (int32_t)(uintptr_t)p;
}

__attribute__((export_name("ptc_free")))
void ptc_free(int32_t ptr) {
    if (ptr != 0) {
        free((void *)(uintptr_t)ptr);
    }
}

static JSValue js_ptc_start_tool(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv) {
    (void)this_val;
    if (argc < 2) {
        return JS_ThrowTypeError(ctx, "__ptc_start_tool requires (tool, argsJson)");
    }
    size_t tool_len = 0;
    const char *tool = JS_ToCStringLen(ctx, &tool_len, argv[0]);
    if (!tool) {
        return JS_EXCEPTION;
    }
    size_t args_len = 0;
    const char *args = JS_ToCStringLen(ctx, &args_len, argv[1]);
    if (!args) {
        JS_FreeCString(ctx, tool);
        return JS_EXCEPTION;
    }
    int32_t handle = host_start_tool(
        (int32_t)(uintptr_t)tool,
        (int32_t)tool_len,
        (int32_t)(uintptr_t)args,
        (int32_t)args_len
    );
    JS_FreeCString(ctx, tool);
    JS_FreeCString(ctx, args);
    return JS_NewInt32(ctx, handle);
}

static const char *BOOTSTRAP_JS =
    "(function() {\n"
    "  const MAX_OUTPUT = 256;\n"
    "  const output = [];\n"
    "  const pending = new Map();\n"
    "  class PtcToolError extends Error {\n"
    "    constructor(tool, message) {\n"
    "      super(String(message));\n"
    "      this.name = 'PtcToolError';\n"
    "      this.tool = String(tool);\n"
    "    }\n"
    "  }\n"
    "  globalThis.PtcToolError = PtcToolError;\n"
    "  function fmt(v) {\n"
    "    if (typeof v === 'string') return v;\n"
    "    try { return JSON.stringify(v); } catch (_) { return String(v); }\n"
    "  }\n"
    "  function pushOut(args) {\n"
    "    if (output.length >= MAX_OUTPUT) return;\n"
    "    output.push(args.map(fmt).join(' ') + '\\n');\n"
    "  }\n"
    "  globalThis.console = {\n"
    "    log: (...a) => pushOut(a),\n"
    "    info: (...a) => pushOut(a),\n"
    "    warn: (...a) => pushOut(a),\n"
    "    error: (...a) => pushOut(a),\n"
    "  };\n"
    "  function invokeTool(name, args) {\n"
    "    let serialized;\n"
    "    try {\n"
    "      serialized = JSON.stringify(args === undefined ? {} : args);\n"
    "    } catch (e) {\n"
    "      return Promise.reject(new PtcToolError(name, 'PTC_INVALID_ARGS: ' + (e && e.message ? e.message : String(e))));\n"
    "    }\n"
    "    if (serialized === undefined) {\n"
    "      serialized = '{}';\n"
    "    }\n"
    "    const handle = __ptc_start_tool(String(name), serialized);\n"
    "    if (handle === -10) return Promise.reject(new PtcToolError(name, 'PTC_TOOL_NOT_ALLOWED: ' + name));\n"
    "    if (handle === -11) return Promise.reject(new PtcToolError(name, 'PTC_TOOL_CALL_LIMIT: exceeded max_tool_calls'));\n"
    "    if (handle < 0) return Promise.reject(new PtcToolError(name, 'PTC_DISPATCH_FAILED: code ' + handle));\n"
    "    return new Promise((resolve, reject) => {\n"
    "      pending.set(handle, { resolve, reject, tool: String(name) });\n"
    "    });\n"
    "  }\n"
    "  globalThis.__ptc_setup_tools = function(allowedTools) {\n"
    "    const base = Object.create(null);\n"
    "    if (Array.isArray(allowedTools)) {\n"
    "      for (const name of allowedTools) {\n"
    "        Object.defineProperty(base, name, {\n"
    "          value: (args) => invokeTool(name, args),\n"
    "          enumerable: true,\n"
    "          writable: false,\n"
    "          configurable: false,\n"
    "        });\n"
    "      }\n"
    "    }\n"
    "    globalThis.tools = new Proxy(base, {\n"
    "      get(target, prop) {\n"
    "        if (typeof prop !== 'string') return undefined;\n"
    "        if (Object.prototype.hasOwnProperty.call(target, prop)) return target[prop];\n"
    "        return (args) => invokeTool(prop, args);\n"
    "      },\n"
    "      set() { return false; },\n"
    "      defineProperty() { return false; },\n"
    "      deleteProperty() { return false; },\n"
    "      setPrototypeOf() { return false; },\n"
    "    });\n"
    "  };\n"
    "  globalThis.__ptc_settle_batch = function(batchJson) {\n"
    "    const items = JSON.parse(batchJson);\n"
    "    for (const item of items) {\n"
    "      const entry = pending.get(item.handle);\n"
    "      if (!entry) continue;\n"
    "      pending.delete(item.handle);\n"
    "      if (item.ok) {\n"
    "        entry.resolve(item.value);\n"
    "      } else {\n"
    "        entry.reject(new PtcToolError(item.tool || entry.tool, item.message || 'tool error'));\n"
    "      }\n"
    "    }\n"
    "  };\n"
    "  globalThis.__ptc_has_pending = function() { return pending.size > 0; };\n"
    "  globalThis.__ptc_get_output = function() { return output; };\n"
    "  globalThis.__ptc_format_result = function(isOk, kind, valOrErr) {\n"
    "    if (!isOk) {\n"
    "      let msg;\n"
    "      if (valOrErr && typeof valOrErr === 'object' && 'message' in valOrErr) {\n"
    "        msg = (valOrErr.name ? valOrErr.name + ': ' : '') + String(valOrErr.message);\n"
    "      } else {\n"
    "        msg = String(valOrErr);\n"
    "      }\n"
    "      return JSON.stringify({ ok: false, kind: kind || 'exception', message: msg, output });\n"
    "    }\n"
    "    if (valOrErr === undefined) {\n"
    "      return JSON.stringify({ ok: true, value: null, output });\n"
    "    }\n"
    "    if (typeof valOrErr === 'function' || typeof valOrErr === 'symbol') {\n"
    "      return JSON.stringify({ ok: false, kind: 'invalid_output', message: 'PTC completion value is not JSON-serializable', output });\n"
    "    }\n"
    "    try {\n"
    "      const checked = JSON.stringify(valOrErr);\n"
    "      if (checked === undefined) {\n"
    "        return JSON.stringify({ ok: false, kind: 'invalid_output', message: 'PTC completion value is not JSON-serializable', output });\n"
    "      }\n"
    "      return JSON.stringify({ ok: true, value: JSON.parse(checked), output });\n"
    "    } catch (e) {\n"
    "      return JSON.stringify({ ok: false, kind: 'invalid_output', message: 'PTC completion value is not lossless JSON: ' + String(e), output });\n"
    "    }\n"
    "  };\n"
    "})();\n";

static int write_out_string(const char *s, size_t len, int32_t out_ptr_ptr, int32_t out_len_ptr) {
    char *buf = (char *)malloc(len > 0 ? len : 1);
    if (!buf) {
        return -1;
    }
    if (len > 0) {
        memcpy(buf, s, len);
    }
    *(int32_t *)(uintptr_t)out_ptr_ptr = (int32_t)(uintptr_t)buf;
    *(int32_t *)(uintptr_t)out_len_ptr = (int32_t)len;
    return 0;
}

static int format_result(
    JSContext *ctx,
    JSValueConst global,
    int is_ok,
    const char *kind,
    JSValueConst val_or_err,
    int32_t out_ptr_ptr,
    int32_t out_len_ptr
) {
    JSValue fn = JS_GetPropertyStr(ctx, global, "__ptc_format_result");
    JSValue argv[3];
    argv[0] = JS_NewBool(ctx, is_ok);
    argv[1] = JS_NewString(ctx, kind ? kind : "exception");
    argv[2] = JS_DupValue(ctx, val_or_err);
    JSValue json_val = JS_Call(ctx, fn, global, 3, argv);
    JS_FreeValue(ctx, argv[0]);
    JS_FreeValue(ctx, argv[1]);
    JS_FreeValue(ctx, argv[2]);
    JS_FreeValue(ctx, fn);

    if (JS_IsException(json_val)) {
        const char *fallback = "{\"ok\":false,\"kind\":\"exception\",\"message\":\"out of memory or serialization failure\",\"output\":[]}";
        JS_FreeValue(ctx, JS_GetException(ctx));
        write_out_string(fallback, strlen(fallback), out_ptr_ptr, out_len_ptr);
        return 1;
    }
    size_t len = 0;
    const char *str = JS_ToCStringLen(ctx, &len, json_val);
    int rc = is_ok ? 0 : 1;
    if (str) {
        if (write_out_string(str, len, out_ptr_ptr, out_len_ptr) != 0) {
            rc = -1;
        }
        JS_FreeCString(ctx, str);
    } else {
        const char *fallback = "{\"ok\":false,\"kind\":\"exception\",\"message\":\"failed to encode result\",\"output\":[]}";
        write_out_string(fallback, strlen(fallback), out_ptr_ptr, out_len_ptr);
        rc = 1;
    }
    JS_FreeValue(ctx, json_val);
    return rc;
}

static int emit_static_error(const char *kind, const char *msg, int32_t out_ptr_ptr, int32_t out_len_ptr) {
    char buf[512];
    int n = snprintf(buf, sizeof(buf), "{\"ok\":false,\"kind\":\"%s\",\"message\":\"%s\",\"output\":[]}", kind, msg);
    if (n < 0) n = 0;
    if ((size_t)n >= sizeof(buf)) n = (int)(sizeof(buf) - 1);
    write_out_string(buf, (size_t)n, out_ptr_ptr, out_len_ptr);
    return 1;
}

// Shared by one-shot run_code and reusable plugin reactors. The plugin
// bootstrap keeps its raw tool and promise bookkeeping out of guest globals.
static int settle(JSContext *ctx, JSValueConst helpers, JSValueConst root_promise,
                  int32_t out_ptr_ptr, int32_t out_len_ptr) {
    JSRuntime *rt = JS_GetRuntime(ctx);
    int rc = 0;
    if (JS_IsException(root_promise)) {
        JSValue exc = JS_GetException(ctx);
        rc = format_result(ctx, helpers, 0, "exception", exc, out_ptr_ptr, out_len_ptr);
        JS_FreeValue(ctx, exc);
    } else {
        for (;;) {
            JSContext *job_ctx = NULL;
            int job_err = 0;
            while ((job_err = JS_ExecutePendingJob(rt, &job_ctx)) > 0) {
                /* keep draining microtasks */
            }
            if (job_err < 0) {
                JSValue exc = JS_GetException(job_ctx ? job_ctx : ctx);
                rc = format_result(ctx, helpers, 0, "exception", exc, out_ptr_ptr, out_len_ptr);
                JS_FreeValue(ctx, exc);
                goto done;
            }

            JSPromiseStateEnum state = JS_PromiseState(ctx, root_promise);
            if (state == JS_PROMISE_FULFILLED) {
                JSValue res = JS_PromiseResult(ctx, root_promise);
                rc = format_result(ctx, helpers, 1, NULL, res, out_ptr_ptr, out_len_ptr);
                JS_FreeValue(ctx, res);
                goto done;
            }
            if (state == JS_PROMISE_REJECTED) {
                JSValue err = JS_PromiseResult(ctx, root_promise);
                rc = format_result(ctx, helpers, 0, "exception", err, out_ptr_ptr, out_len_ptr);
                JS_FreeValue(ctx, err);
                goto done;
            }

            JSValue has_pending_fn = JS_GetPropertyStr(ctx, helpers, "__ptc_has_pending");
            JSValue has_pending_val = JS_Call(ctx, has_pending_fn, helpers, 0, NULL);
            int has_pending = JS_ToBool(ctx, has_pending_val);
            JS_FreeValue(ctx, has_pending_val);
            JS_FreeValue(ctx, has_pending_fn);
            if (!has_pending) {
                JSValue msg = JS_NewString(ctx, "PTC program returned an unresolved Promise");
                rc = format_result(ctx, helpers, 0, "exception", msg, out_ptr_ptr, out_len_ptr);
                JS_FreeValue(ctx, msg);
                goto done;
            }

            int32_t batch_ptr = 0;
            int32_t batch_len = 0;
            int32_t polled = host_poll_tools(
                (int32_t)(uintptr_t)&batch_ptr,
                (int32_t)(uintptr_t)&batch_len
            );
            if (polled <= 0 || batch_ptr == 0 || batch_len <= 0) {
                JSValue msg = JS_NewString(ctx, "PTC host tool polling terminated unexpectedly");
                rc = format_result(ctx, helpers, 0, "protocol", msg, out_ptr_ptr, out_len_ptr);
                JS_FreeValue(ctx, msg);
                goto done;
            }

            JSValue batch_str = JS_NewStringLen(ctx, (const char *)(uintptr_t)batch_ptr, (size_t)batch_len);
            free((void *)(uintptr_t)batch_ptr);
            JSValue settle_fn = JS_GetPropertyStr(ctx, helpers, "__ptc_settle_batch");
            JSValue settle_res = JS_Call(ctx, settle_fn, helpers, 1, &batch_str);
            JS_FreeValue(ctx, batch_str);
            JS_FreeValue(ctx, settle_fn);
            if (JS_IsException(settle_res)) {
                JSValue exc = JS_GetException(ctx);
                rc = format_result(ctx, helpers, 0, "protocol", exc, out_ptr_ptr, out_len_ptr);
                JS_FreeValue(ctx, exc);
                goto done;
            }
            JS_FreeValue(ctx, settle_res);
        }
    }

done:
    return rc;
}

__attribute__((export_name("ptc_eval")))
int32_t ptc_eval(int32_t req_ptr, int32_t req_len, int32_t out_ptr_ptr, int32_t out_len_ptr) {
    if (req_ptr == 0 || req_len <= 0) {
        return emit_static_error("protocol", "empty PTC request", out_ptr_ptr, out_len_ptr);
    }
    const char *req_str = (const char *)(uintptr_t)req_ptr;

    JSRuntime *rt = JS_NewRuntime();
    if (!rt) {
        return emit_static_error("worker_exit", "failed to create QuickJS runtime", out_ptr_ptr, out_len_ptr);
    }
    JS_SetMaxStackSize(rt, 512 * 1024);

    JSContext *ctx = JS_NewContext(rt);
    if (!ctx) {
        JS_FreeRuntime(rt);
        return emit_static_error("worker_exit", "failed to create QuickJS context", out_ptr_ptr, out_len_ptr);
    }

    JSValue global = JS_GetGlobalObject(ctx);
    JS_SetPropertyStr(ctx, global, "__ptc_start_tool", JS_NewCFunction(ctx, js_ptc_start_tool, "__ptc_start_tool", 2));

    JSValue boot = JS_Eval(ctx, BOOTSTRAP_JS, strlen(BOOTSTRAP_JS), "<ptc-bootstrap>", JS_EVAL_TYPE_GLOBAL);
    if (JS_IsException(boot)) {
        JSValue exc = JS_GetException(ctx);
        int rc = format_result(ctx, global, 0, "worker_exit", exc, out_ptr_ptr, out_len_ptr);
        JS_FreeValue(ctx, exc);
        JS_FreeValue(ctx, global);
        JS_FreeContext(ctx);
        JS_FreeRuntime(rt);
        return rc;
    }
    JS_FreeValue(ctx, boot);

    JSValue req = JS_ParseJSON(ctx, req_str, (size_t)req_len, "<ptc-request>");
    if (JS_IsException(req)) {
        JSValue exc = JS_GetException(ctx);
        int rc = format_result(ctx, global, 0, "protocol", exc, out_ptr_ptr, out_len_ptr);
        JS_FreeValue(ctx, exc);
        JS_FreeValue(ctx, global);
        JS_FreeContext(ctx);
        JS_FreeRuntime(rt);
        return rc;
    }

    JSValue mem_val = JS_GetPropertyStr(ctx, req, "max_memory_bytes");
    int64_t mem_limit = 0;
    if (JS_ToInt64(ctx, &mem_limit, mem_val) == 0 && mem_limit >= 256 * 1024) {
        JS_SetMemoryLimit(rt, (size_t)mem_limit);
    }
    JS_FreeValue(ctx, mem_val);

    JSValue input_val = JS_GetPropertyStr(ctx, req, "input");
    JS_SetPropertyStr(ctx, global, "input", input_val);

    JSValue allowed_val = JS_GetPropertyStr(ctx, req, "allowed_tools");
    JSValue setup_fn = JS_GetPropertyStr(ctx, global, "__ptc_setup_tools");
    JSValue setup_res = JS_Call(ctx, setup_fn, global, 1, &allowed_val);
    JS_FreeValue(ctx, setup_res);
    JS_FreeValue(ctx, setup_fn);
    JS_FreeValue(ctx, allowed_val);

    JSValue source_val = JS_GetPropertyStr(ctx, req, "source");
    size_t src_len = 0;
    const char *src = JS_ToCStringLen(ctx, &src_len, source_val);
    if (!src) {
        JSValue exc = JS_GetException(ctx);
        int rc = format_result(ctx, global, 0, "protocol", exc, out_ptr_ptr, out_len_ptr);
        JS_FreeValue(ctx, exc);
        JS_FreeValue(ctx, source_val);
        JS_FreeValue(ctx, req);
        JS_FreeValue(ctx, global);
        JS_FreeContext(ctx);
        JS_FreeRuntime(rt);
        return rc;
    }

    const char *prefix = "\"use strict\";\n(async function(input, tools) {\n";
    const char *suffix = "\n; if (typeof main === 'function') { return await main(input); }\n})(globalThis.input, globalThis.tools)";
    size_t wrapped_len = strlen(prefix) + src_len + strlen(suffix);
    char *wrapped = (char *)malloc(wrapped_len + 1);
    if (!wrapped) {
        JS_FreeCString(ctx, src);
        JS_FreeValue(ctx, source_val);
        JS_FreeValue(ctx, req);
        JS_FreeValue(ctx, global);
        JS_FreeContext(ctx);
        JS_FreeRuntime(rt);
        return emit_static_error("worker_exit", "out of memory allocating program wrapper", out_ptr_ptr, out_len_ptr);
    }
    memcpy(wrapped, prefix, strlen(prefix));
    memcpy(wrapped + strlen(prefix), src, src_len);
    memcpy(wrapped + strlen(prefix) + src_len, suffix, strlen(suffix));
    wrapped[wrapped_len] = '\0';

    JS_FreeCString(ctx, src);
    JS_FreeValue(ctx, source_val);
    JS_FreeValue(ctx, req);

    JSValue root_promise = JS_Eval(ctx, wrapped, wrapped_len, "<ptc-program>", JS_EVAL_TYPE_GLOBAL);
    free(wrapped);

    int rc = settle(ctx, global, root_promise, out_ptr_ptr, out_len_ptr);
    JS_FreeValue(ctx, root_promise);
    JS_FreeValue(ctx, global);
    JS_FreeContext(ctx);
    JS_FreeRuntime(rt);
    return rc;
}

#include "ptc_plugin.h"
