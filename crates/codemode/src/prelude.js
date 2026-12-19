// The script API. The engine calls this function one time before the script.
// `call` and `log` are host functions. Only this file can reach them.
(function (call, log, names, servers) {
  "use strict";
  // The built-ins that the output uses. A script cannot replace them.
  const stringify = JSON.stringify;
  const toArray = Array.from;
  const ErrorType = Error;
  const MapType = Map;
  const SetType = Set;
  // The lines of the stack of an error. A line is one frame.
  const frames = (error) => {
    const stack = typeof error.stack === "string" ? error.stack.trim() : "";
    return stack === "" ? [] : stack.split("\n").map((frame) => frame.trim());
  };
  // The text in the place of a value that contains itself.
  const CIRCULAR = "[Circular]";
  const holds = (list, item) => {
    for (let i = 0; i < list.length; i += 1) if (list[i] === item) return true;
    return false;
  };
  // `JSON.stringify` gives `{}` for an `Error`, a `Map`, and a `Set`. Each
  // one gets a form with its data.
  //
  // `JSON.stringify` finds a cycle only if it gets one object two times. It
  // gets a new form each time for such a value, so it does not find a cycle
  // through an error cause, a `Map`, or a `Set`. The replacer finds it:
  // `open` has each object from the root to the holder of the current
  // value, with the value that it is the form of.
  const withData = () => {
    const open = [];
    return function (_key, value) {
      let depth = open.length;
      while (depth > 0 && open[depth - 1].form !== this) depth -= 1;
      open.length = depth;
      let form = value;
      if (value instanceof ErrorType) {
        form = { name: String(value.name), message: String(value.message) };
        const stack = frames(value);
        if (stack.length > 0) form.stack = stack;
        if ("cause" in value) form.cause = value.cause;
      } else if (value instanceof MapType) {
        form = { Map: toArray(value) };
      } else if (value instanceof SetType) {
        form = { Set: toArray(value) };
      }
      if (form !== value) {
        for (let i = 0; i < depth; i += 1) if (open[i].value === value) return CIRCULAR;
      }
      if (typeof form === "object" && form !== null) open[depth] = { form, value };
      return form;
    };
  };
  // The text of an error: the name, the message, the stack, and the cause.
  // `seen` has the errors from the first one to this one. An error that is
  // its own cause, directly or not, shows one time.
  const errorText = (error, seen) => {
    seen[seen.length] = error;
    let text = `${error.name}: ${error.message}`;
    for (const frame of frames(error)) text += `\n    ${frame}`;
    if (!("cause" in error)) return text;
    const cause = error.cause;
    if (!(cause instanceof ErrorType)) return `${text}\ncause: ${line(cause)}`;
    return `${text}\ncause: ${holds(seen, cause) ? CIRCULAR : errorText(cause, seen)}`;
  };
  // The text of a value. The result is `undefined` for a value with no JSON
  // form, for example a function. A cycle or a BigInt throws.
  const show = (value, space) => {
    if (typeof value === "string") return value;
    if (value instanceof ErrorType) return errorText(value, []);
    return stringify(value, withData(), space);
  };
  // The text of one value of a console call. It does not throw.
  const line = (value) => {
    try {
      const text = show(value);
      return text === undefined ? String(value) : text;
    } catch (_) {
      return Object.prototype.toString.call(value);
    }
  };
  // The engine uses `show` for the result of the script.
  Object.defineProperty(globalThis, "__sawyerShow", { value: show });
  const write = (...values) => log(values.map(line).join(" "));
  globalThis.console = Object.freeze({
    log: write,
    info: write,
    warn: write,
    error: write,
    debug: write,
  });
  // One function of the script API. `name` is the name of the tool in the
  // run, and `path` is the name of the function in an error text.
  const bind = (name, path) => async (args) => {
    // Record the call site now. An error from the host has no script frames.
    const site = new Error();
    try {
      return await call(name, JSON.stringify(args === undefined ? {} : args));
    } catch (error) {
      const reason = error instanceof Error ? error.message : String(error);
      site.message = `${path}: ${reason}`;
      throw site;
    }
  };
  const tools = {};
  for (const name of names) tools[name] = bind(name, `tools.${name}`);
  globalThis.tools = Object.freeze(tools);
  // The tools of the MCP servers: one object for each server. An object
  // with no prototype has only the names of the configuration. Thus a
  // server or a tool with the name `__proto__` or `constructor` is a plain
  // key, and a script reaches nothing else through these objects.
  const list = JSON.parse(servers);
  if (list.length > 0) {
    const mcp = Object.create(null);
    for (const [server, toolNames] of list) {
      const object = Object.create(null);
      for (const name of toolNames) object[name] = bind(name, `mcp.${server}.${name}`);
      mcp[server] = Object.freeze(object);
    }
    globalThis.mcp = Object.freeze(mcp);
  }
})
