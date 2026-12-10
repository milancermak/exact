// Manifest helpers for `rust.data` and host-pinned `rust.native` crates in app.json.
import { readFileSync } from 'node:fs';

/** A constructor's literal arguments, as the web and native entries copy them. */
const LITERAL = /^(?:-?\d[\d_]*(?:\.\d[\d_]*)?(?:[eE][+-]?\d[\d_]*)?(?:[iuf](?:8|16|32|64|128|size))?|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])'|true|false)$/;

function literalArguments(text) {
  const items = [];
  let start = 0, quote = null;
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (quote) {
      if (c === '\\') i++;
      else if (c === quote) quote = null;
    } else if (c === '"' || c === "'") {
      quote = c;
    } else if (c === ',') {
      items.push(text.slice(start, i));
      start = i + 1;
    }
  }
  if (quote) return false;
  items.push(text.slice(start));
  return (items.length === 1 && !items[0].trim()) || items.every(item => LITERAL.test(item.trim()));
}

function parseRustCrate(spec, field, allowPackages) {
  const at = `app.json ${field}`;
  const hint = allowPackages
    ? '{ "crate": "<name>-data", "type": "<name>_data::<Type>" }'
    : '{ "crate": "<name>-native", "type": "<name>_native::<Type>" }';
  if (!spec || typeof spec !== 'object' || Array.isArray(spec)) throw new Error(`${at} is an object: ${hint}`);
  const allowed = allowPackages ? ['crate', 'type', 'source', 'packages'] : ['crate', 'type', 'source'];
  const extra = Object.keys(spec).find(key => !allowed.includes(key));
  if (extra) throw new Error(`${at} takes ${allowed.join(', ')}, not ${extra}`);
  if (typeof spec.crate !== 'string' || !/^[A-Za-z0-9_-]+$/.test(spec.crate)) {
    throw new Error(`${at}.crate is the crate's Cargo package name`);
  }
  if (typeof spec.type !== 'string' || !/^[A-Za-z_]\w*(?:::[A-Za-z_]\w*)+$/.test(spec.type)) {
    throw new Error(`${at}.type is a path from the crate's library, as \`pinapp_data::Pins\``);
  }
  const ty = spec.type, source = spec.source ?? `${ty}::default()`;
  const rest = typeof source === 'string' && source.startsWith(ty) ? source.slice(ty.length) : null;
  const constructs = rest === '' || rest === '::default()' || (rest?.startsWith('::new(') && rest.endsWith(')') && literalArguments(rest.slice(6, -1)));
  if (!constructs) {
    throw new Error(`${at}.source is \`${ty}\`, \`${ty}::default()\` or \`${ty}::new(…)\` with literal arguments, not ${JSON.stringify(source)}`);
  }
  return { krate: spec.crate, ty, lib: ty.split('::')[0], source };
}

/** app.json's `rust.data` (LLP 1153.003 D2) as `{ krate, ty, lib, source, packages? }`, or null. */
export function rustDataOf(manifest) {
  const data = manifest.rust?.data;
  if (data === undefined) return null;
  const parsed = parseRustCrate(data, 'rust.data', true);
  const packages = data.packages ?? [];
  if (!Array.isArray(packages) || packages.some(p => typeof p !== 'string' || !/^(@[A-Za-z0-9._-]+\/[A-Za-z0-9._-]+|[A-Za-z0-9_-][A-Za-z0-9._-]*)$/.test(p) || p.split('/').some(s => s === '.' || s === '..' || s === '@.' || s === '@..'))) {
    throw new Error('app.json rust.data.packages must be an array of package names, as ["@exact/clipboard"]');
  }
  return { ...parsed, ...(data.packages !== undefined ? { packages } : {}) };
}

/** app.json's host-pinned `rust.native` as `{ krate, ty, lib, source }`, or null. */
export function rustNativeOf(manifest) {
  const native = manifest.rust?.native;
  if (native === undefined) return null;
  const parsed = parseRustCrate(native, 'rust.native', false);
  const data = rustDataOf(manifest);
  if (!data) throw new Error('app.json rust.native requires rust.data');
  if (data.krate === parsed.krate) {
    throw new Error(`app.json's rust.native.crate (${parsed.krate}) must be a separate crate from rust.data.crate`);
  }
  return parsed;
}

/** Emit `fn exact_rust_native()` for a generated mixed-app native shell (`exact_painted`). */
export function rustNativeFn(hostCrate, rustNative) {
  if (!rustNative) return '';
  return `fn exact_rust_native() -> ::std::option::Option<::${hostCrate}::rust_native::Install> {\n`
    + `    fn __make() -> ::${rustNative.ty} { ::${rustNative.source} }\n`
    + `    ::std::option::Option::Some(::${hostCrate}::rust_native::Install::from_fn(|ctx| {\n`
    + `        ::${hostCrate}::rust_native::RustNative::start(__make(), ctx)\n`
    + `    }))\n`
    + `}\n`;
}

/** Format the refusal message for an undeclared workspace data crate beside app.json. */
export function undeclaredDataCrate(found, consequence, crates, manifest) {
  const crate = crates[0] ?? { name: '<crate>' };
  const lib = (() => { try { return Bun.TOML.parse(readFileSync(crate.manifest, 'utf8')).lib?.name; } catch { return undefined; } })() ?? (crates.length ? crate.name.replaceAll('-', '_') : '<library>');
  const mode = typeof manifest.rust === 'string' ? manifest.rust : manifest.rust?.mode;
  const among = crates.length > 1 ? ` (the data crate: one of ${crates.map(c => c.name).join(', ')})` : '';
  return `${found}, and app.json names no rust.data: ${consequence}. Name the data crate and the source it answers with in app.json${among}, as apps/forma-host/app.json does:\n`
    + `  "rust": { ${mode ? `"mode": ${JSON.stringify(mode)}, ` : ''}"data": { "crate": "${crate.name}", "type": "${lib}::<Type>", "source": "${lib}::<Type>::new(…)" } }\n`
    + `"source" is the type itself, its ::default() (when "source" is left out) or its ::new(…) with literal arguments; a source `
    + `built from anything else is a module of its own, named in rust.module.package (LLP 1153.003 D2).`;
}
