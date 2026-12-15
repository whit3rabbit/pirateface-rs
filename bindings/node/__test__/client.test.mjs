// Offline: every endpoint points at a closed local port, caches live in a temp folder.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createRequire } from 'node:module'

// Nothing listens on port 9: no test can reach the real site or Hugging Face.
process.env.PF_API = 'http://127.0.0.1:9'
process.env.HF_ENDPOINT = 'http://127.0.0.1:9'
process.env.PF_NO_RESCUE = '1'

const { Client, CancelToken } = createRequire(import.meta.url)('../index.js')

function client(t) {
  const dir = mkdtempSync(join(tmpdir(), 'pf-node-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  return new Client({ hfToken: '', hfCache: join(dir, 'hub'), cacheDir: join(dir, 'pf'), useSwarm: false })
}

test('bad repo ids are invalid', async (t) => {
  await assert.rejects(client(t).plan({ repo: '../etc' }), /^Error: invalid: /)
})

test('a cancelled token stops the call', async (t) => {
  const token = new CancelToken()
  token.cancel()
  assert.equal(token.isCancelled(), true)
  await assert.rejects(client(t).download({ repo: 'org/model' }, null, token), (e) => e.code === 'Cancelled')
})

test('unreachable endpoints say so', async (t) => {
  await assert.rejects(client(t).get('org/model', 'config.json'), /unreachable: /)
})

test('bad options are refused', () => {
  assert.throws(() => new Client({ noUpload: true, uploadRate: 10 }), /invalid: /)
})

test('oversized requests are refused before any request goes out', async (t) => {
  const c = client(t)
  await assert.rejects(c.plan({ repo: 'org/model', concurrency: 65 }), /^Error: invalid: concurrency/)
  const files = Array.from({ length: 10_001 }, (_, i) => `f${i}`)
  await assert.rejects(c.plan({ repo: 'org/model', files }), /^Error: invalid: files/)
})
