//! ES2023 `cua` object-API facade and `inspect(...)` prelude for QuickJS-NG `cua_run_code`.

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

  function currentSnapshot(appHandle) {
    const current = observed.get(appHandle);
    if (!current) {
      throw new Error("Read getAccessibilityTree before using element operations on this surface");
    }
    return current.snapshotId;
  }

  function coordinateParams(appHandle, windowId) {
    const current = observed.get(appHandle);
    if (current && (current.windowId === undefined || current.windowId === windowId)) {
      return { snapshotId: current.snapshotId };
    }
    return {};
  }

  function createSurface(target, capabilities, paramsFor, requireAx, requireKb) {
    const scopedCall = (method, params) => dispatch({ method, params: paramsFor(params || {}) });
    const systemInputOpt = (method, useSystemInput) => {
      if (useSystemInput !== undefined) {
        if (!capabilities.systemInput) {
          throw new Error(method + " useSystemInput: not accepted under current policy");
        }
        return { useSystemInput };
      }
      return {};
    };
    const elementParams = () => ({ snapshotId: currentSnapshot(target.appHandle) });

    const surface = {
      async show() {
        return await scopedCall("show", {});
      },
      async getAccessibilityTree(options) {
        requireAx();
        observed.delete(target.appHandle);
        const opts = options || {};
        const req = {};
        if (opts.maxElements !== undefined) req.maxElements = opts.maxElements;
        if (opts.maxDepth !== undefined) req.maxDepth = opts.maxDepth;
        if (opts.includeMenus !== undefined) req.includeMenus = opts.includeMenus;
        if (opts.details !== undefined) req.details = opts.details;
        if (opts.showDiff !== undefined) req.showDiff = opts.showDiff;
        const state = await scopedCall("getState", req);
        observed.set(target.appHandle, {
          snapshotId: state.snapshotId,
          windowId: target.windowId,
        });
        return state.tree;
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
        const opts = options || {};
        const params = { ...elementParams(), elementId, text };
        if (opts.prefix !== undefined) params.prefix = opts.prefix;
        if (opts.suffix !== undefined) params.suffix = opts.suffix;
        if (opts.selectionType !== undefined) params.selectionType = opts.selectionType;
        return await scopedCall("selectText", params);
      },
      async typeText(text) {
        requireKb();
        return await scopedCall("typeText", { text });
      },
      async paste(text, options) {
        requireKb();
        const params = { text };
        if (options && options.format !== undefined) params.format = options.format;
        return await scopedCall("paste", params);
      },
      async pressKey(key, modifiers, options) {
        requireKb();
        return await scopedCall("pressKey", {
          key,
          modifiers: Array.isArray(modifiers) ? [...modifiers] : [],
          ...systemInputOpt("pressKey", options && options.useSystemInput),
        });
      },
      async sendKeyEvent(key, direction, options) {
        requireKb();
        return await scopedCall("sendKeyEvent", {
          key,
          direction,
          ...systemInputOpt("sendKeyEvent", options && options.useSystemInput),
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
        const opts = options || {};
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
          x: targetPoint[0],
          y: targetPoint[1],
          ...extra,
        });
      },
      async toggleMouse(mouseButton, direction, options) {
        return await base.scopedCall("toggleMouse", {
          mouseButton,
          direction,
          ...base.systemInputOpt("toggleMouse", options && options.useSystemInput),
        });
      },
      async click(targetPoint, options) {
        const opts = options || {};
        const mouseButton = opts.mouseButton || "left";
        const clickCount = opts.clickCount || 1;
        if (mouseButton !== "left" && clickCount !== 1) {
          throw new Error("Only left double-click is supported");
        }
        const common = {
          ...(opts.modifiers ? { modifiers: [...opts.modifiers] } : {}),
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
          x: targetPoint[0],
          y: targetPoint[1],
          mouseButton,
          clickCount,
          ...common,
        });
      },
      async scroll(options) {
        const opts = options || {};
        if ((opts.deltaLinesX || 0) === 0 && (opts.deltaLinesY || 0) === 0) {
          throw new Error("At least one scroll delta must be nonzero");
        }
        return await base.scopedCall("scroll", {
          ...coordinateParams(appHandle, windowId),
          x: opts.x,
          y: opts.y,
          deltaLinesX: opts.deltaLinesX || 0,
          deltaLinesY: opts.deltaLinesY || 0,
          ...(opts.relative !== undefined ? { relative: opts.relative } : {}),
        });
      },
      async drag(from, to, options) {
        const opts = options || {};
        return await base.scopedCall("drag", {
          ...coordinateParams(appHandle, windowId),
          fromX: from[0],
          fromY: from[1],
          toX: to[0],
          toY: to[1],
          ...(opts.relative !== undefined ? { relative: opts.relative } : {}),
          ...(opts.mouseButton ? { mouseButton: opts.mouseButton } : {}),
          ...(opts.modifiers ? { modifiers: [...opts.modifiers] } : {}),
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
    return {
      ...base.surface,
      appHandle,
      async launch() {
        return await base.scopedCall("launchApp", {});
      },
      async activate() {
        return await base.scopedCall("activate", {});
      },
      async getWindows() {
        return await base.scopedCall("listWindows", {});
      },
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
      const caps = await api.getCapabilities();
      const res = await dispatch({ method: "getApp", params: { selector } });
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
