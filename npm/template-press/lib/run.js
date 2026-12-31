'use strict';
const { spawnSync } = require('node:child_process');

const PLATFORM_PACKAGES = {
  'linux-arm64': '@smorinlabs/template-press-linux-arm64',
  'linux-x64': '@smorinlabs/template-press-linux-x64',
  'darwin-x64': '@smorinlabs/template-press-darwin-x64',
  'darwin-arm64': '@smorinlabs/template-press-darwin-arm64',
  'win32-x64': '@smorinlabs/template-press-win32-x64',
};

function run(binName) {
  const key = `${process.platform}-${process.arch}`;
  const pkg = PLATFORM_PACKAGES[key];
  if (!pkg) {
    console.error(`template-press: unsupported platform: ${key}`);
    process.exit(1);
  }
  const exe = process.platform === 'win32' ? `${binName}.exe` : binName;
  let binPath;
  try {
    binPath = require.resolve(`${pkg}/bin/${exe}`);
  } catch {
    console.error(
      `template-press: platform package ${pkg} is missing.\n` +
        'It is an optionalDependency — reinstall without --no-optional / --omit=optional.'
    );
    process.exit(1);
  }
  const result = spawnSync(binPath, process.argv.slice(2), { stdio: 'inherit' });
  if (result.error) {
    console.error(`template-press: failed to launch ${exe}: ${result.error.message}`);
    process.exit(1);
  }
  if (result.signal) {
    process.kill(process.pid, result.signal);
  }
  process.exit(result.status === null ? 1 : result.status);
}

module.exports = { run };
