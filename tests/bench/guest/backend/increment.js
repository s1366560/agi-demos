function handleTool(_name, args) { return { n: args.n + 1 }; }
function interceptEvent(env) { return { n: env.payload.n + 1 }; }
