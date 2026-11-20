// The JSON Schema subset that route bodies and tool arguments are written in: type, properties,
// (one name or a list, "null" among them), required, additionalProperties (must be false on objects), enum, minLength, maxLength, minimum,
// maximum, items, maxItems, plus description/title. A schema using anything else is refused when
// it is registered, so a check is never silently skipped.
const KEYWORDS = new Set(["type", "properties", "required", "additionalProperties", "enum", "minLength", "maxLength",
  "minimum", "maximum", "items", "maxItems", "description", "title"]);

export function checkSchema(schema, where) {
  // Every part is checked whatever `type` says, and every keyword's value has its one shape, so a
  // keyword outside the subset cannot hide where the check does not look (protocol/schema-cases.json,
  // the cases marked `gap`; the Rust twin is app/src-tauri/src/base/runtime/toolhost/schema.rs).
  const has = (key) => Object.hasOwn(schema, key);
  const refuse = (what) => {
    throw new Error(`${where}: ${what}`);
  };
  if (!isPlainObject(schema)) refuse("a schema must be an object");
  for (const key of Object.keys(schema)) if (!KEYWORDS.has(key)) refuse(`unsupported schema keyword ${key}`);
  for (const type of has("type") ? [schema.type].flat() : []) {
    if (typeof type !== "string" || !Object.hasOwn(TYPES, type)) refuse(`unknown type ${type}`);
  }
  if (schema.type === "object" && !has("additionalProperties")) refuse("objects must set additionalProperties: false");
  if (has("additionalProperties") && schema.additionalProperties !== false) refuse("objects must set additionalProperties: false");
  for (const word of ["description", "title"]) if (has(word) && typeof schema[word] !== "string") refuse(`${word} must be a string`);
  for (const word of ["minLength", "maxLength", "maxItems"]) {
    if (has(word) && !(Number.isInteger(schema[word]) && schema[word] >= 0)) refuse(`${word} must be a non-negative integer`);
  }
  for (const word of ["minimum", "maximum"]) if (has(word) && !Number.isFinite(schema[word])) refuse(`${word} must be a number`);
  if (has("required") && !(Array.isArray(schema.required) && schema.required.every((n) => typeof n === "string"))) {
    refuse("required must be a list of names");
  }
  if (has("enum") && !(Array.isArray(schema.enum) && schema.enum.every((v) => v === null || typeof v !== "object"))) {
    refuse("enum must be a list of strings, numbers, booleans or null");
  }
  if (has("properties")) {
    if (!isPlainObject(schema.properties)) refuse("properties must be an object");
    for (const [name, sub] of Object.entries(schema.properties)) checkSchema(sub, `${where}.${name}`);
  }
  if (has("items")) checkSchema(schema.items, `${where}[]`);
}

const isPlainObject = (v) => typeof v === "object" && v !== null && !Array.isArray(v);

const TYPES = {
  object: (v) => typeof v === "object" && v !== null && !Array.isArray(v),
  array: Array.isArray,
  string: (v) => typeof v === "string",
  integer: Number.isSafeInteger,
  number: Number.isFinite,
  boolean: (v) => typeof v === "boolean",
  null: (v) => v === null,
};

const typeName = (type) => (type === "integer" ? "an integer" : type === "null" ? "null" : `a ${type}`);

// The first thing wrong with `value`, as a sentence a model can act on, or null.
export function validate(schema, value, at = "arguments") {
  const types = schema.type === undefined ? [] : [schema.type].flat();
  if (types.length && !types.some((type) => TYPES[type](value))) return `${at} must be ${types.map(typeName).join(" or ")}`;
  if (schema.enum && !schema.enum.includes(value)) return `${at} must be one of ${schema.enum.map((e) => JSON.stringify(e)).join(", ")}`;
  if (typeof value === "string") {
    const length = [...value].length;
    if (schema.minLength !== undefined && length < schema.minLength) return `${at} must be at least ${schema.minLength} characters`;
    if (schema.maxLength !== undefined && length > schema.maxLength) return `${at} must be at most ${schema.maxLength} characters`;
  }
  if (typeof value === "number") {
    if (schema.minimum !== undefined && value < schema.minimum) return `${at} must be at least ${schema.minimum}`;
    if (schema.maximum !== undefined && value > schema.maximum) return `${at} must be at most ${schema.maximum}`;
  }
  if (Array.isArray(value)) {
    if (schema.maxItems !== undefined && value.length > schema.maxItems) return `${at} must have at most ${schema.maxItems} items`;
    for (const [i, item] of value.entries()) {
      const error = schema.items && validate(schema.items, item, `${at}[${i}]`);
      if (error) return error;
    }
  }
  if (TYPES.object(value)) {
    for (const name of schema.required || []) if (!Object.hasOwn(value, name)) return `${at}.${name} is required`;
    for (const [name, item] of Object.entries(value)) {
      const sub = schema.properties && Object.hasOwn(schema.properties, name) ? schema.properties[name] : null;
      if (!sub) return `${at}.${name} is not a known field`;
      const error = validate(sub, item, `${at}.${name}`);
      if (error) return error;
    }
  }
  return null;
}
