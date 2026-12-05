import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('..', import.meta.url));
const scope = '@ark-ci';
const name = `${scope}/agent-retro-kit`;
const [binary, output] = process.argv.slice(2);
assert(binary && output, 'usage: node npm/smoke.mjs path/to/current/ark output-directory');

function run(command, args, options) {
  return execFileSync(command, args, { cwd: root, encoding: 'utf8', ...options }).trim();
}

function pack(executable, destination) {
  return run(process.execPath, ['npm/pack.mjs', scope, executable, destination]).split('\n');
}

function buildPrevious(directory, currentVersion) {
  mkdirSync(directory);
  cpSync(join(root, 'src'), join(directory, 'src'), { recursive: true });
  const previousVersion = '0.0.0-smoke';
  for (const file of ['Cargo.toml', 'Cargo.lock']) {
    const source = readFileSync(join(root, file), 'utf8');
    const packageVersion = `name = "ark"\nversion = "${currentVersion}"`;
    assert(source.includes(packageVersion), `missing ark version in ${file}`);
    writeFileSync(join(directory, file), source.replace(packageVersion, `name = "ark"\nversion = "${previousVersion}"`));
  }
  const target = join(root, 'target', 'npm-smoke');
  execFileSync('cargo', ['build', '--locked', '--target-dir', target], {
    cwd: directory,
    stdio: 'inherit',
  });
  return join(target, 'debug', 'ark');
}

async function verifyInstall(directory, tarballs, previousVersion, currentVersion) {
  const packages = new Map();
  const archives = new Map();
  for (const file of tarballs) {
    const manifest = JSON.parse(run('tar', ['-xOf', file, 'package/package.json']));
    const { name, version } = manifest;
    const urlPath = `/${name}/-/${version}.tgz`;
    archives.set(urlPath, readFileSync(file));
    if (!packages.has(name)) packages.set(name, {});
    packages.get(name)[version] = { ...manifest, dist: { tarball: urlPath } };
  }
  const registry = createServer((request, response) => {
    const path = decodeURIComponent(request.url);
    const archive = archives.get(path);
    const versions = packages.get(path.slice(1));
    if (archive) {
      response.end(archive);
    } else if (versions) {
      response.setHeader('content-type', 'application/json');
      response.end(JSON.stringify({
        'dist-tags': { latest: currentVersion },
        versions: Object.fromEntries(Object.entries(versions).map(([version, entry]) => [
          version, { ...entry, dist: { tarball: origin + entry.dist.tarball } },
        ])),
      }));
    } else {
      response.writeHead(404).end();
    }
  });
  await new Promise((resolve) => registry.listen(0, '127.0.0.1', resolve));
  const origin = `http://127.0.0.1:${registry.address().port}`;
  try {
    const prefix = join(directory, "global ark's prefix");
    const project = join(directory, 'project');
    const nodeBin = join(directory, 'bin');
    mkdirSync(project);
    mkdirSync(nodeBin);
    symlinkSync(process.execPath, join(nodeBin, 'node'));
    const npm = run('which', ['npm']);
    const env = {
      ...process.env,
      PATH: nodeBin,
      npm_config_userconfig: join(directory, 'user.npmrc'),
      npm_config_globalconfig: join(directory, 'global.npmrc'),
      npm_config_cache: join(directory, 'npm-cache'),
    };
    const launcher = join(prefix, 'bin', 'ark');
    const options = { cwd: project, env };
    const session = '12111111-1111-4111-8111-111111111111';
    const stop = (hook, promptId, stopHookActive = false) => run(hook.command, hook.args, {
      ...options,
      env: { ...env, CLAUDE_PROJECT_DIR: project },
      input: JSON.stringify({
        hook_event_name: 'Stop', session_id: session, prompt_id: promptId,
        cwd: project, stop_hook_active: stopHookActive,
      }),
    });

    await install(npm, prefix, origin, previousVersion, options);
    assert.equal(run(launcher, ['--version'], options), `ark ${previousVersion}`);
    run(launcher, ['init'], { ...options, input: 'y\n' });
    const settingsPath = join(project, '.claude', 'settings.json');
    const settings = readFileSync(settingsPath, 'utf8');
    const hook = JSON.parse(settings).hooks.Stop.flatMap(({ hooks }) => hooks)
      .find(({ command }) => command === launcher);
    assert(hook, 'init did not register the stable npm launch path');
    const first = '12111111-1111-4111-8111-111111111112';
    assertRetrospective(stop(hook, first));
    assert.equal(stop(hook, first, true), '');

    await install(npm, prefix, origin, currentVersion, options);
    assert.equal(run(launcher, ['--version'], options), `ark ${currentVersion}`);
    assert.equal(readFileSync(settingsPath, 'utf8'), settings);
    assert.equal(stop(hook, first), '');
    const second = '12111111-1111-4111-8111-111111111113';
    assertRetrospective(stop(hook, second));
    assert.equal(stop(hook, second), '');
    console.log(`npm install and upgrade passed on ${process.platform}-${process.arch}`);
  } finally {
    registry.close();
  }
}

function install(npm, prefix, registry, version, options) {
  return new Promise((resolve, reject) => {
    const child = spawn(npm, [
      'install', '--global', '--prefix', prefix, '--registry', registry,
      '--no-audit', '--no-fund', '--ignore-scripts', '--fetch-retries=0', `${name}@${version}`,
    ], { ...options, stdio: 'inherit' });
    child.on('error', reject);
    child.on('exit', (code) => code === 0 ? resolve() : reject(new Error(`npm install exited with ${code}`)));
  });
}

function assertRetrospective(response) {
  const hook = JSON.parse(response).hookSpecificOutput;
  assert.equal(hook.hookEventName, 'Stop');
  assert(hook.additionalContext);
}

const temp = mkdtempSync(join(tmpdir(), 'ark-npm-'));
try {
  const currentVersion = run(resolve(binary), ['--version']).split(' ')[1];
  const previous = buildPrevious(join(temp, 'previous'), currentVersion);
  const previousVersion = run(previous, ['--version']).split(' ')[1];
  const tarballs = [...pack(binary, output), ...pack(previous, join(temp, 'archives'))];
  await verifyInstall(temp, tarballs, previousVersion, currentVersion);
} finally {
  rmSync(temp, { recursive: true, force: true });
}
