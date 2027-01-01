// Enforces the workspace crate dependency boundaries.
//
// Dependency layers:
//   sonalloy-schema, sonalloy-dsp-sys       domain schema and native DSP boundary
//   sonalloy-runtime                       -> schema, dsp-sys
//   sonalloy-core                          -> runtime, schema, dsp-sys
//   sonalloy-capi, sonalloy-cli, sonalloy-plugin
//                                          -> core, runtime, schema
//
// Every dependency edge, including dev and build dependencies, must point to
// an allowed crate. External dependencies must respect the boundaries documented
// in docs/architecture.md: schema has no audio/FFI/FFT dependencies, runtime has
// no audio decoding, loudness metering, or FFT dependencies, core has no CLI or
// platform audio I/O dependencies, capi has no CLI or audio-device dependencies, and the plugin
// leaves audio devices to the host. The plugin framework is confined to sonalloy-plugin.
import { execFileSync } from 'node:child_process';
import { dirname, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '../..');

const ALLOWED_INTERNAL = new Map([
  ['sonalloy-dsp-sys', []],
  ['sonalloy-schema', []],
  ['sonalloy-runtime', ['sonalloy-schema', 'sonalloy-dsp-sys']],
  ['sonalloy-core', ['sonalloy-runtime', 'sonalloy-schema', 'sonalloy-dsp-sys']],
  ['sonalloy-capi', ['sonalloy-core', 'sonalloy-runtime', 'sonalloy-schema']],
  ['sonalloy-cli', ['sonalloy-core', 'sonalloy-runtime', 'sonalloy-schema']],
  ['sonalloy-plugin', ['sonalloy-core', 'sonalloy-runtime', 'sonalloy-schema']],
]);

const FORBIDDEN_EXTERNAL = new Map([
  [
    'sonalloy-schema',
    [
      'symphonia',
      'rubato',
      'ebur128',
      'realfft',
      'rustfft',
      'cpal',
      'midir',
      'hound',
      'nice-plug',
    ],
  ],
  ['sonalloy-runtime', ['symphonia', 'rubato', 'ebur128', 'rustfft', 'nice-plug']],
  [
    'sonalloy-core',
    ['clap', 'hound', 'midly', 'cpal', 'midir', 'crossbeam-queue', 'nice-plug'],
  ],
  ['sonalloy-capi', ['cpal', 'midir', 'clap', 'nice-plug']],
  ['sonalloy-dsp-sys', ['nice-plug']],
  ['sonalloy-cli', ['nice-plug']],
  ['sonalloy-plugin', ['cpal', 'midir', 'clap']],
]);

function dependencyKind(dep) {
  return dep.kind ?? 'normal';
}

export function verifyCrateDeps() {
  const metadata = JSON.parse(
    execFileSync('cargo', ['metadata', '--format-version', '1', '--no-deps'], {
      cwd: root,
      encoding: 'utf8',
    }),
  );

  const workspaceIds = new Set(metadata.workspace_members);
  const packages = metadata.packages.filter((pkg) => workspaceIds.has(pkg.id));
  const workspaceNames = new Set(packages.map((pkg) => pkg.name));
  const errors = [];

  for (const pkg of packages) {
    if (!ALLOWED_INTERNAL.has(pkg.name)) {
      errors.push(
        `${pkg.name}: workspace crate is missing from the allowed table in scripts/verify/crate-deps.mjs`,
      );
    }
    if (!FORBIDDEN_EXTERNAL.has(pkg.name)) {
      errors.push(
        `${pkg.name}: workspace crate is missing from the forbidden dependency table in scripts/verify/crate-deps.mjs`,
      );
    }
  }
  for (const name of ALLOWED_INTERNAL.keys()) {
    if (!workspaceNames.has(name)) {
      errors.push(`${name}: in the allowed table but not a workspace crate; remove the entry`);
    }
  }
  for (const name of FORBIDDEN_EXTERNAL.keys()) {
    if (!workspaceNames.has(name)) {
      errors.push(
        `${name}: in the forbidden dependency table but not a workspace crate; remove the entry`,
      );
    }
  }

  for (const pkg of packages) {
    const allowed = new Set(ALLOWED_INTERNAL.get(pkg.name) ?? []);
    const forbidden = new Set(FORBIDDEN_EXTERNAL.get(pkg.name) ?? []);
    for (const dep of pkg.dependencies) {
      const kind = dependencyKind(dep);
      if (workspaceNames.has(dep.name) || dep.name.startsWith('sonalloy-')) {
        if (!allowed.has(dep.name)) {
          errors.push(
            `${pkg.name} -> ${dep.name} (${kind}): dependency is not in the allowed crate layer table`,
          );
        }
        continue;
      }
      if (forbidden.has(dep.name)) {
        errors.push(
          `${pkg.name} -> ${dep.name} (${kind}): dependency crosses the crate boundary`,
        );
      }
    }
  }

  if (errors.length > 0) {
    throw new Error(
      `Crate dependency boundaries violated:\n${errors.map((error) => `  ${error}`).join('\n')}`,
    );
  }
  console.log(`Crate dependency boundaries OK (${packages.length} workspace crates).`);
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  try {
    verifyCrateDeps();
  } catch (error) {
    console.error(error instanceof Error ? error.message : String(error));
    process.exit(1);
  }
}
