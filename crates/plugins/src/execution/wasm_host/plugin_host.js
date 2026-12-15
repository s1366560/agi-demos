((_rawTools) => {
    const _Object = Object;
    const _create = _Object.create;
    const _freeze = _Object.freeze;
    const _defineProperty = _Object.defineProperty;
    const _rawBridge = _rawTools["__agistack_host_api"];
    const _call1 = (op, k1, v1) => {
        const arg = _create(null);
        arg.op = op;
        arg[k1] = v1;
        return _rawBridge(arg);
    };
    const _call2 = (op, k1, v1, k2, v2) => {
        const arg = _create(null);
        arg.op = op;
        arg[k1] = v1;
        arg[k2] = v2;
        return _rawBridge(arg);
    };
    const _frozenHost = _freeze({
        events: _freeze({
            publish: (topic, payload) => _call2("events.publish", "topic", topic, "payload", payload === undefined ? _create(null) : payload),
            request: (topic, payload) => _call2("events.request", "topic", topic, "payload", payload === undefined ? _create(null) : payload),
        }),
        storage: _freeze({
            get: (key) => _call1("storage.get", "key", key),
            set: (key, value) => _call2("storage.set", "key", key, "value", value),
            delete: (key) => _call1("storage.delete", "key", key),
            list: (prefix) => _call1("storage.list", "prefix", prefix || ""),
        }),
        secret: _freeze({
            get: (key) => _call1("secret.get", "key", key),
            set: (key, value) => _call2("secret.set", "key", key, "value", value),
            delete: (key) => _call1("secret.delete", "key", key),
        }),
    });
    const _safeTools = _freeze(new Proxy(_create(null), {
        get(_target, prop) {
            if (prop === "__agistack_host_api" || typeof prop !== "string") {
                throw new Error("access to reserved host bridge tool is forbidden");
            }
            return _rawTools[prop];
        },
    }));
    _defineProperty(globalThis, "host", {
        value: _frozenHost,
        writable: false,
        configurable: false,
        enumerable: true,
    });
    _defineProperty(globalThis, "tools", {
        value: _safeTools,
        writable: false,
        configurable: false,
        enumerable: true,
    });
    _defineProperty(globalThis, "__ptc_setup_tools", {
        value: undefined,
        writable: false,
        configurable: false,
        enumerable: false,
    });
})(globalThis.tools);
