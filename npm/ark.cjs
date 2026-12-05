#!/usr/bin/env node
const { spawnSync } = require('node:child_process');
const { constants } = require('node:os');
const { dirname, join, resolve } = require('node:path');
const manifest = require('./package.json');

function run() {
  const platform = `${process.platform}-${process.arch}`;
  const dependency = `${manifest.name}-${platform}`;
  if (!Object.hasOwn(manifest.optionalDependencies, dependency)) {
    throw new Error(`unsupported platform ${platform}`);
  }

  let packageFile;
  try {
    packageFile = require.resolve(`${dependency}/package.json`);
  } catch (error) {
    if (error.code !== 'MODULE_NOT_FOUND') throw error;
    throw new Error(`missing ${dependency}. Reinstall with optional dependencies enabled.`);
  }

  const result = spawnSync(join(dirname(packageFile), 'bin', 'ark'), process.argv.slice(2), {
    env: { ...process.env, ARK_LAUNCHER: resolve(process.argv[1]) },
    stdio: 'inherit',
  });
  if (result.error) throw result.error;
  return result.status ?? 128 + constants.signals[result.signal];
}

try {
  process.exitCode = run();
} catch (error) {
  console.error(`ark: ${error.message}`);
  process.exitCode = 1;
}
