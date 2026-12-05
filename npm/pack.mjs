import { execFileSync } from 'node:child_process';
import { chmodSync, copyFileSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import assert from 'node:assert/strict';

const [scope, binaryPath, outputPath] = process.argv.slice(2);
if (!/^@[a-z0-9][a-z0-9-]*$/.test(scope ?? '') || !binaryPath || !outputPath) {
  throw new Error('usage: node npm/pack.mjs @scope path/to/ark output-directory');
}

const platforms = [
  ['darwin', 'arm64'],
  ['darwin', 'x64'],
  ['linux', 'arm64'],
  ['linux', 'x64'],
];
const platform = platforms.find(([os, cpu]) => os === process.platform && cpu === process.arch);
assert(platform, `unsupported packaging host ${process.platform}-${process.arch}`);

const root = fileURLToPath(new URL('..', import.meta.url));
const output = resolve(outputPath);
const binary = resolve(binaryPath);
const versionOutput = execFileSync(binary, ['--version'], { encoding: 'utf8' }).trim();
const version = /^ark (\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)$/.exec(versionOutput)?.[1];
assert(version, `unexpected binary version: ${versionOutput}`);

const name = `${scope}/agent-retro-kit`;
const platformName = (os, cpu) => `${name}-${os}-${cpu}`;
const common = {
  version,
  license: 'MIT',
  repository: { type: 'git', url: 'git+https://github.com/leedonggyu1848/agent-retro-kit.git' },
};

function pack(staging, directory, manifest, sources) {
  const cwd = join(staging, directory);
  mkdirSync(cwd);
  for (const [source, destination] of sources) {
    const target = join(cwd, destination);
    mkdirSync(dirname(target), { recursive: true });
    copyFileSync(source, target);
    if (destination === 'bin/ark' || destination === 'ark.cjs') chmodSync(target, 0o755);
  }

  const files = sources.map(([, destination]) => destination);
  writeFileSync(join(cwd, 'package.json'), JSON.stringify({ ...common, ...manifest, files }, null, 2) + '\n');
  const options = { cwd, encoding: 'utf8' };
  const [preview] = JSON.parse(execFileSync('npm', ['pack', '--dry-run', '--json'], options));
  assert.deepEqual(preview.files.map(({ path }) => path).sort(), [...files, 'package.json'].sort());

  const [artifact] = JSON.parse(execFileSync('npm', ['pack', '--json', '--pack-destination', output], options));
  console.log(join(output, artifact.filename));
}

mkdirSync(output, { recursive: true });
const staging = mkdtempSync(join(output, 'pack-'));
try {
  const license = [join(root, 'LICENSE'), 'LICENSE'];
  pack(staging, 'main', {
    name,
    description: 'Review and apply coding agent retrospective proposals locally',
    bin: { ark: 'ark.cjs' },
    engines: { node: '>=20' },
    optionalDependencies: Object.fromEntries(platforms.map(([os, cpu]) => [platformName(os, cpu), version])),
  }, [license, [join(root, 'npm', 'ark.cjs'), 'ark.cjs'], [join(root, 'README.md'), 'README.md']]);

  const [os, cpu] = platform;
  pack(staging, 'platform', { name: platformName(os, cpu), os: [os], cpu: [cpu] }, [
    license, [binary, 'bin/ark'],
  ]);
} finally {
  rmSync(staging, { recursive: true, force: true });
}
