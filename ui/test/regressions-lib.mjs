// Shared set-up for the regressions-*.mjs property tests: each property captures the rule a past
// bug fix in ui/src established (ledger: docs/overhaul-2026-11-30/regressions.md).
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import * as esbuild from 'esbuild';
import fc from 'fast-check';

export { fc };
export const here = dirname(fileURLToPath(import.meta.url));

/** Bundles one ui/src entry (with its imports) and imports the result. */
export function bundle(entry) {
  const out = esbuild.buildSync({
    entryPoints: [join(here, '..', 'src', entry)],
    bundle: true,
    format: 'esm',
    platform: 'neutral',
    write: false,
    logLevel: 'silent',
  });
  return import(`data:text/javascript;base64,${Buffer.from(out.outputFiles[0].contents).toString('base64')}`);
}

/** Runs a property with a small, fixed budget so the suite stays fast and reproducible. */
export function check(property, numRuns = 150) {
  fc.assert(property, { numRuns });
}

/** A favicon data: URI that every favicon field accepts. */
export const FAV = 'data:image/png;base64,iVBORw0KGgo=';
