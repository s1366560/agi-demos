//! ES2023 `cua` object-API facade and `inspect(...)` prelude for QuickJS-NG `cua_run_code`.

use agistack_core::agent::{PtcOutcome, PtcQuota, PtcRequest};
use agistack_core::CoreError;
use agistack_cua_contracts::TOOL_CUA;
use serde_json::{json, Value};

use crate::{CuaHeldInput, DshCuaEngine, DshCuaError, DshCuaRequest, DSH_CUA_METHODS};

/// Apply the same input schema at the MCP and plugin execution boundaries.
pub fn build_cua_request(program_id: String, args: &Value) -> Result<PtcRequest, DshCuaError> {
    let invalid = |message: &str| DshCuaError::new("INVALID_PARAMS", message);
    let code = args
        .get("code")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| invalid("cua_run_code requires non-empty 'code'"))?;
    if args.as_object().is_some_and(|obj| {
        obj.keys()
            .any(|k| !matches!(k.as_str(), "code" | "timeout_ms"))
    }) {
        return Err(invalid("cua_run_code accepts only 'code' and 'timeout_ms'"));
    }
    let mut quota = PtcQuota::default();
    if let Some(timeout) = args.get("timeout_ms") {
        quota.max_wall_ms = timeout
            .as_u64()
            .filter(|ms| (100..=120_000).contains(ms))
            .ok_or_else(|| invalid("timeout_ms must be an integer from 100 through 120000"))?;
    }
    Ok(PtcRequest {
        program_id,
        source: wrap_cua_program(code),
        input: Value::Null,
        allowed_tools: vec![TOOL_CUA.to_owned()],
        quota,
    })
}

/// Only values selected by `inspect` or `return` belong in the caller's transcript.
/// Keep audit metadata without duplicating AX trees, screenshots or typed text.
pub fn cua_run_output(outcome: PtcOutcome, held: Vec<CuaHeldInput>) -> Value {
    let mut records = outcome.tool_records;
    let mut output = outcome.output;
    // PTC truncation replaces JSON with a partial string. It cannot be
    // attached as an image, and the preview can contain raw screenshot bytes.
    if outcome.output_truncated
        && records.iter().any(|record| {
            record.tool == TOOL_CUA
                && !record.is_error
                && record.arguments["method"] == "screenshot"
        })
    {
        if let Some(fields) = output.as_object_mut() {
            fields.remove("preview");
            fields.insert(
                "message".into(),
                json!("Output limit reached. Inspect one screenshot at a time."),
            );
        }
    }
    for record in &mut records {
        let method = record
            .arguments
            .get("method")
            .and_then(Value::as_str)
            .filter(|method| DSH_CUA_METHODS.contains(method));
        record.result_preview = method.unwrap_or(TOOL_CUA).to_owned();
        record.arguments = json!({ "method": method });
        record.output = Value::Null;
    }
    json!({
        "output": output,
        "output_truncated": outcome.output_truncated,
        "tool_records": records,
        "held_inputs": held,
    })
}

/// A failed program cannot complete its paired key-up or mouse-up operations.
pub async fn cua_run_failure(engine: &DshCuaEngine, session_id: &str, error: CoreError) -> String {
    if !engine.sessions.needs_input_cleanup(session_id) {
        return error.to_string();
    }
    let release = DshCuaRequest {
        method: "releaseHeldInputs".into(),
        params: json!({}),
    };
    match engine.execute(session_id, &release).await {
        Ok(_) => error.to_string(),
        Err(cleanup) => {
            format!("{error}. Failed to release held inputs: {cleanup}. Retry cua_reset.")
        }
    }
}

/// JavaScript prelude defining `createCuaApi`, `globalThis.cua`, and `globalThis.inspect`
/// inside `WasmtimePtcRuntime` (mirroring DSH `packages/computer-use/cua/src/api.ts`).
pub const CUA_JS_PRELUDE: &str = r#"
const __cuaInspected = [];
function inspect(...values) {
  for (const value of values) {
    __cuaInspected.push(value);
  }
  return values.length === 1 ? values[0] : values;
}

function __cuaCreateApi(dispatch) {
  const observed = new Map();

  function currentSnapshot({ appHandle, windowId }) {
    const current = observed.get(appHandle);
    if (!current || current.windowId !== windowId) {
      throw new Error("Read await win.getElements() or getAccessibilityTree() on this surface first. Use the returned elementId within this same program.");
    }
    return current.snapshotId;
  }

  function coordinateParams(appHandle, windowId) {
    const current = observed.get(appHandle);
    if (current && current.windowId === windowId) {
      return { snapshotId: current.snapshotId };
    }
    return {};
  }

  function point(value) {
    if (!Array.isArray(value) || value.length !== 2 || !Number.isFinite(value[0]) || !Number.isFinite(value[1])) {
      throw new Error("INVALID_PARAMS: expected a finite [x, y] coordinate pair");
    }
    return { x: value[0], y: value[1] };
  }

  function checkedModifiers(value = []) {
    if (!Array.isArray(value) || !value.every(m => typeof m === "string" && m.trim())) {
      throw new Error("INVALID_PARAMS: modifiers must be an array of non-empty strings");
    }
    return [...value];
  }

  function checkedOptions(value = {}, fields) {
    if (!value || typeof value !== "object" || Array.isArray(value) ||
        Object.keys(value).some(key => !fields.includes(key))) {
      throw new Error("INVALID_PARAMS: expected an options object with only " + fields.join(", "));
    }
    return value;
  }

  function createSurface(target, capabilities, paramsFor, requireAx, requireKb) {
    const scopedCall = (method, params) => dispatch({ method, params: paramsFor(params || {}) });
    const systemInputOpt = (method, useSystemInput) => {
      if (useSystemInput === undefined || useSystemInput === false) return {};
      if (useSystemInput !== true) {
        throw new Error("INVALID_PARAMS: " + method + " useSystemInput must be a boolean");
      }
      if (capabilities.systemInput !== true) {
        throw new Error("SYSTEM_INPUT_BLOCKED: " + method + " useSystemInput is unavailable");
      }
      return { useSystemInput };
    };
    const elementParams = () => ({ snapshotId: currentSnapshot(target) });

    const observe = async (options, details) => {
      requireAx();
      observed.delete(target.appHandle);
      const req = checkedOptions(options, ["maxElements", "maxDepth", "includeMenus", "details", "showDiff"]);
      const state = await scopedCall("getState", details ? { ...req, details: true } : req);
      observed.set(target.appHandle, {
        snapshotId: state.snapshotId,
        windowId: target.windowId,
      });
      return state;
    };
    const surface = {
      async show() {
        return await scopedCall("show", {});
      },
      async getAccessibilityTree(options) {
        return (await observe(options, false)).tree;
      },
      async getElements(options) {
        const state = await observe(options, true);
        if (!Array.isArray(state.elements)) {
          throw new Error("Structured elements unavailable. Use getAccessibilityTree() for text.");
        }
        return state.elements;
      },
      async listActions(elementId) {
        requireAx();
        return await scopedCall("listActions", { ...elementParams(), elementId });
      },
      async getActionSchema(action) {
        return await dispatch({ method: "getActionSchema", params: { action } });
      },
      async performAction(elementId, name, argument) {
        requireAx();
        const params = { ...elementParams(), elementId, action: name };
        if (argument !== undefined) params.argument = argument;
        return await scopedCall("performAction", params);
      },
      async selectItem(elementId) {
        requireAx();
        return await scopedCall("performAction", { ...elementParams(), elementId, action: "AXSelect" });
      },
      async invoke(elementId) {
        requireAx();
        return await scopedCall("invoke", { ...elementParams(), elementId });
      },
      async setValue(elementId, value) {
        requireAx();
        return await scopedCall("setValue", { ...elementParams(), elementId, value });
      },
      async selectText(elementId, text, options) {
        requireAx();
        const opts = checkedOptions(options, ["prefix", "suffix", "selectionType"]);
        return await scopedCall("selectText", { ...elementParams(), elementId, text, ...opts });
      },
      async typeText(text) {
        requireKb();
        return await scopedCall("typeText", { text });
      },
      async paste(text, options) {
        requireKb();
        return await scopedCall("paste", { text, ...checkedOptions(options, ["format"]) });
      },
      async pressKey(key, modifiers, options) {
        requireKb();
        return await scopedCall("pressKey", {
          key,
          modifiers: checkedModifiers(modifiers),
          ...systemInputOpt("pressKey", checkedOptions(options, ["useSystemInput"]).useSystemInput),
        });
      },
      async sendKeyEvent(key, direction, options) {
        requireKb();
        return await scopedCall("sendKeyEvent", {
          key,
          direction,
          ...systemInputOpt("sendKeyEvent", checkedOptions(options, ["useSystemInput"]).useSystemInput),
        });
      },
    };
    return { surface, scopedCall, elementParams, systemInputOpt };
  }

  function createWindow(appHandle, windowId, capabilities) {
    const base = createSurface(
      { appHandle, windowId },
      capabilities,
      (p) => ({ ...p, appHandle, windowId }),
      () => {},
      () => {
        if (!Array.isArray(capabilities.keyboard) || !capabilities.keyboard.includes("window")) {
          throw new Error("Window-scoped keyboard input is not supported on current platform.");
        }
      },
    );
    return {
      ...base.surface,
      windowId,
      async getScreenshot() {
        return await base.scopedCall("screenshot", {});
      },
      async mouseMove(targetPoint, options) {
        const opts = checkedOptions(options, ["relative", "useSystemInput"]);
        const extra = {
          ...(opts.relative !== undefined ? { relative: opts.relative } : {}),
          ...base.systemInputOpt("mouseMove", opts.useSystemInput),
        };
        if (typeof targetPoint === "string") {
          return await base.scopedCall("mouseMove", {
            ...base.elementParams(),
            elementId: targetPoint,
            ...extra,
          });
        }
        return await base.scopedCall("mouseMove", {
          ...coordinateParams(appHandle, windowId),
          ...point(targetPoint),
          ...extra,
        });
      },
      async toggleMouse(mouseButton, direction, options) {
        return await base.scopedCall("toggleMouse", {
          mouseButton,
          direction,
          ...base.systemInputOpt("toggleMouse", checkedOptions(options, ["useSystemInput"]).useSystemInput),
        });
      },
      async click(targetPoint, options) {
        const opts = checkedOptions(options, ["mouseButton", "clickCount", "modifiers", "holdMs", "relative", "useSystemInput"]);
        const { mouseButton = "left", clickCount = 1 } = opts;
        if (mouseButton !== "left" && clickCount !== 1) {
          throw new Error("Only left double-click is supported");
        }
        const common = {
          ...(opts.modifiers !== undefined ? { modifiers: checkedModifiers(opts.modifiers) } : {}),
          ...(opts.holdMs !== undefined ? { holdMs: opts.holdMs } : {}),
          ...(opts.relative !== undefined ? { relative: opts.relative } : {}),
          ...base.systemInputOpt("click", opts.useSystemInput),
        };
        if (typeof targetPoint === "string") {
          return await base.scopedCall("click", {
            ...base.elementParams(),
            elementId: targetPoint,
            ...(mouseButton !== "left" ? { mouseButton } : {}),
            ...(clickCount !== 1 ? { clickCount } : {}),
            ...common,
          });
        }
        return await base.scopedCall("click", {
          ...coordinateParams(appHandle, windowId),
          ...point(targetPoint),
          mouseButton,
          clickCount,
          ...common,
        });
      },
      async scroll(options) {
        const opts = checkedOptions(options, ["x", "y", "deltaLinesX", "deltaLinesY", "relative"]);
        const { deltaLinesX = 0, deltaLinesY = 0 } = opts;
        if (!Number.isFinite(deltaLinesX) || !Number.isFinite(deltaLinesY)) {
          throw new Error("INVALID_PARAMS: scroll deltas must be finite numbers");
        }
        if (deltaLinesX === 0 && deltaLinesY === 0) {
          throw new Error("At least one scroll delta must be nonzero");
        }
        return await base.scopedCall("scroll", {
          ...coordinateParams(appHandle, windowId),
          x: opts.x,
          y: opts.y,
          deltaLinesX,
          deltaLinesY,
          ...(opts.relative !== undefined ? { relative: opts.relative } : {}),
        });
      },
      async drag(from, to, options) {
        const opts = checkedOptions(options, ["relative", "mouseButton", "modifiers", "useSystemInput"]);
        const start = point(from);
        const end = point(to);
        return await base.scopedCall("drag", {
          ...coordinateParams(appHandle, windowId),
          fromX: start.x,
          fromY: start.y,
          toX: end.x,
          toY: end.y,
          ...(opts.relative !== undefined ? { relative: opts.relative } : {}),
          ...(opts.mouseButton !== undefined ? { mouseButton: opts.mouseButton } : {}),
          ...(opts.modifiers !== undefined ? { modifiers: checkedModifiers(opts.modifiers) } : {}),
          ...base.systemInputOpt("drag", opts.useSystemInput),
        });
      },
    };
  }

  function createApp(appHandle, capabilities) {
    const base = createSurface(
      { appHandle },
      capabilities,
      (p) => ({ ...p, appHandle }),
      () => {
        if (!capabilities.appLevelAccessibility) {
          throw new Error("Application-level accessibility is not supported on current platform; observe a window instead.");
        }
      },
      () => {
        if (!Array.isArray(capabilities.keyboard) || !capabilities.keyboard.includes("app")) {
          throw new Error("App-scoped keyboard input is not supported on current platform.");
        }
      },
    );
    // Both names resolve the same scoped window list. Methods are local to
    // the current script and do not change inspect()/JSON metadata.
    const getWindows = async () => {
      const rows = await base.scopedCall("listWindows", {});
      if (!Array.isArray(rows)) throw new Error("Invalid listWindows response");
      return rows.map(row => {
        if (!row || typeof row.windowId !== "string" || !row.windowId) {
          throw new Error("Missing windowId in listWindows response");
        }
        const win = createWindow(appHandle, row.windowId, capabilities);
        for (const [name, method] of Object.entries(win)) {
          if (typeof method === "function") Object.defineProperty(row, name, { value: method, enumerable: false });
        }
        return row;
      });
    };
    return {
      ...base.surface,
      appHandle,
      async launch() {
        return await base.scopedCall("launchApp", {});
      },
      async activate() {
        return await base.scopedCall("activate", {});
      },
      getWindows,
      listWindows: getWindows,
      async getWindow(windowId) {
        if (typeof windowId !== "string" || windowId.length === 0) {
          throw new Error("getWindow windowId must be a non-empty string");
        }
        return createWindow(appHandle, windowId, capabilities);
      },
    };
  }

  const api = {
    async getCapabilities() {
      return await dispatch({ method: "getCapabilities", params: {} });
    },
    async listApps() {
      const rows = await dispatch({ method: "listApps", params: {} });
      return (Array.isArray(rows) ? rows : []).map((row) => {
        const selector = row.id || row.bundleId || (row.isRunning && row.pid !== undefined ? String(row.pid) : row.name);
        return { ...row, id: selector, displayName: row.displayName || row.name };
      });
    },
    async findApps(query) {
      return await dispatch({ method: "findApps", params: { query: query === undefined ? null : query } });
    },
    async getState() {
      return { apps: await api.listApps(), browsers: [] };
    },
    async getApp(selector) {
      if (typeof selector !== "string" || selector.trim().length === 0) {
        throw new Error("getApp selector must be a non-empty string");
      }
      const res = await dispatch({ method: "getApp", params: { selector } });
      const caps = await api.getCapabilities();
      return createApp(res.appHandle, caps);
    },
  };
  return api;
}

const cua = __cuaCreateApi((req) => tools.cua(req));
globalThis.cua = cua;
globalThis.inspect = inspect;
"#;

/// Wrap user `cua_run_code` statements with the preinstalled `cua` object API and `inspect(...)`.
pub fn wrap_cua_program(user_code: &str) -> String {
    format!(
        "{CUA_JS_PRELUDE}\nconst __userResult = await (async () => {{\n{user_code}\n}})();\nreturn {{ inspected: __cuaInspected, result: __userResult === undefined ? null : __userResult }};\n"
    )
}
