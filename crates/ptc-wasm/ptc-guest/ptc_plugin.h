/*
 * One plugin context per Wasmtime Store. Store destruction reclaims the
 * entire reactor, including after traps. run_code still uses ptc_eval.
 */
static JSContext *plugin_ctx;
static JSValue plugin_helpers;
static JSValue plugin_dispatch;

/* Compilation never evaluates the entry. Only host-compiled bytecode from
 * this exact reactor may reach JS_ReadObject, regardless of package contents. */
__attribute__((export_name("ptc_plugin_compile")))
int32_t ptc_plugin_compile(int32_t src, int32_t len, int32_t out, int32_t out_len, int32_t heap_limit) {
    if (!src || len <= 0 || heap_limit <= 0) return -1;
    JSRuntime *rt = JS_NewRuntime();
    if (!rt) return -1;
    JS_SetMemoryLimit(rt, (size_t)heap_limit);
    JS_SetMaxStackSize(rt, 448 * 1024);
    JSContext *ctx = JS_NewContext(rt);
    if (!ctx) return -1;
    JSValue code = JS_Eval(ctx, (const char *)(uintptr_t)src, (size_t)len, "<plugin>",
                           JS_EVAL_TYPE_GLOBAL | JS_EVAL_FLAG_COMPILE_ONLY);
    int32_t rc = -1;
    if (JS_IsException(code)) {
        JSValue error = JS_GetException(ctx);
        size_t n = 0;
        const char *message = JS_ToCStringLen(ctx, &n, error);
        if (message) {
            if (!write_out_string(message, n, out, out_len)) rc = 1;
            JS_FreeCString(ctx, message);
        }
        JS_FreeValue(ctx, error);
    } else {
        size_t n = 0;
        uint8_t *bytes = JS_WriteObject(ctx, &n, code,
            JS_WRITE_OBJ_BYTECODE | JS_WRITE_OBJ_STRIP_SOURCE | JS_WRITE_OBJ_STRIP_DEBUG);
        if (bytes) {
            rc = write_out_string((const char *)bytes, n, out, out_len);
            js_free(ctx, bytes);
        }
    }
    JS_FreeValue(ctx, code);
    JS_FreeContext(ctx);
    JS_FreeRuntime(rt);
    return rc;
}

/* Capture the raw C bridge in a lexical closure, without exposing it under
 * globalThis. Retain the private helpers exclusively from C. */
static int setup_plugin(JSContext *ctx, JSValueConst allowed) {
    const char *prefix = "(function(__ptc_start_tool){";
    const char *suffix = "})";
    size_t n = strlen(prefix) + strlen(BOOTSTRAP_JS) + strlen(suffix);
    char *source = malloc(n + 1);
    if (!source) return -1;
    snprintf(source, n + 1, "%s%s%s", prefix, BOOTSTRAP_JS, suffix);
    JSValue init = JS_Eval(ctx, source, n, "<ptc-bootstrap>", JS_EVAL_TYPE_GLOBAL);
    free(source);
    if (!JS_IsFunction(ctx, init)) return -1;
    JSValue start = JS_NewCFunction(ctx, js_ptc_start_tool, "invoke", 2);
    JSValue boot = JS_Call(ctx, init, JS_UNDEFINED, 1, &start);
    JS_FreeValue(ctx, init);
    JS_FreeValue(ctx, start);
    if (JS_IsException(boot)) return -1;
    JS_FreeValue(ctx, boot);

    JSValue global = JS_GetGlobalObject(ctx);
    JSValue setup = JS_GetPropertyStr(ctx, global, "__ptc_setup_tools");
    JSValue ready = JS_Call(ctx, setup, global, 1, &allowed);
    JS_FreeValue(ctx, setup);
    if (JS_IsException(ready)) return -1;
    JS_FreeValue(ctx, ready);
    plugin_helpers = JS_NewObjectProto(ctx, JS_NULL);
    const char *names[] = {"__ptc_setup_tools", "__ptc_settle_batch", "__ptc_has_pending",
                           "__ptc_get_output", "__ptc_format_result", NULL};
    for (const char **name = names; *name; ++name) {
        JSValue helper = JS_GetPropertyStr(ctx, global, *name);
        if (!JS_IsFunction(ctx, helper)) return -1;
        if (JS_SetPropertyStr(ctx, plugin_helpers, *name, helper) < 0) return -1;
        if (JS_SetPropertyStr(ctx, global, *name, JS_UNDEFINED) < 0) return -1;
    }
    JS_FreeValue(ctx, global);
    return 0;
}

__attribute__((export_name("ptc_plugin_load")))
int32_t ptc_plugin_load(int32_t code, int32_t len, int32_t tools, int32_t tools_len, int32_t heap_limit) {
    if (plugin_ctx || !code || len <= 0 || !tools || tools_len <= 0 || heap_limit <= 0) return -1;
    JSRuntime *rt = JS_NewRuntime();
    if (!rt) return -1;
    JS_SetMaxStackSize(rt, 448 * 1024);
    JS_SetMemoryLimit(rt, (size_t)heap_limit);
    JSContext *ctx = JS_NewContext(rt);
    if (!ctx) return -1;
    JSValue allowed = JS_ParseJSON(ctx, (const char *)(uintptr_t)tools, (size_t)tools_len, "<tools>");
    if (JS_IsException(allowed) || setup_plugin(ctx, allowed) < 0) return -1;
    JS_FreeValue(ctx, allowed);
    JSValue obj = JS_ReadObject(ctx, (const uint8_t *)(uintptr_t)code, (size_t)len, JS_READ_OBJ_BYTECODE);
    if (JS_IsException(obj)) return -1;
    plugin_dispatch = JS_EvalFunction(ctx, obj);
    if (!JS_IsFunction(ctx, plugin_dispatch)) return -1;
    plugin_ctx = ctx;
    return 0;
}

__attribute__((export_name("ptc_plugin_call")))
int32_t ptc_plugin_call(int32_t req, int32_t len, int32_t out, int32_t out_len) {
    JSContext *ctx = plugin_ctx;
    if (!ctx || !req || len <= 0) return -1;
    JSValue input = JS_ParseJSON(ctx, (const char *)(uintptr_t)req, (size_t)len, "<request>");
    if (JS_IsException(input)) return -1;
    JSValue promise = JS_Call(ctx, plugin_dispatch, JS_UNDEFINED, 1, &input);
    JS_FreeValue(ctx, input);
    int32_t rc = settle(ctx, plugin_helpers, promise, out, out_len);
    JS_FreeValue(ctx, promise);
    if (rc != 0) return rc;

    // Discard the Store on unawaited host calls or new microtasks scheduled by
    // custom JSON serializers. No work may escape to the next invocation.
    JSValue fn = JS_GetPropertyStr(ctx, plugin_helpers, "__ptc_has_pending");
    JSValue pending = JS_Call(ctx, fn, plugin_helpers, 0, NULL);
    JS_FreeValue(ctx, fn);
    if (JS_IsException(pending) || JS_ToBool(ctx, pending)) return -1;
    JS_FreeValue(ctx, pending);
    fn = JS_GetPropertyStr(ctx, plugin_helpers, "__ptc_get_output");
    JSValue output = JS_Call(ctx, fn, plugin_helpers, 0, NULL);
    JS_FreeValue(ctx, fn);
    if (JS_IsException(output) || JS_SetPropertyStr(ctx, output, "length", JS_NewInt32(ctx, 0)) < 0)
        return -1;
    JS_FreeValue(ctx, output);
    return JS_IsJobPending(JS_GetRuntime(ctx)) ? -1 : 0;
}
