```js
const found = await tools.find({ pattern: "*.toml", limit: 20 });
// Keep only the lines that are paths. The output can also hold a notice.
const files = found.split("\n").filter((line) => line.endsWith(".toml"));
const texts = await Promise.all(files.map((path) => tools.read({ path })));
files.filter((_, i) => texts[i].includes("serde"));
```
