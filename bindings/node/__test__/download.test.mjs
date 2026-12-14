// A full download against a local mock of Hugging Face and the site (no swarm, no network).
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { createServer } from 'node:http'
import { mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createRequire } from 'node:module'

const COMMIT = '89abcdef0123456789abcdef0123456789abcdef'
const BODY = Buffer.from('{"hidden_size": 8}')
const SHA = createHash('sha256').update(BODY).digest('hex')

test('download places verified bytes and reports events', async (t) => {
  const server = createServer((req, res) => {
    const path = new URL(req.url, 'http://x').pathname // HF requests carry query strings
    if (path === '/api/models/org/tiny/revision/main') {
      res.setHeader('content-type', 'application/json')
      res.end(JSON.stringify({ sha: COMMIT, siblings: [{ rfilename: 'config.json', size: BODY.length, lfs: { sha256: SHA, size: BODY.length } }] }))
    } else if (path === `/org/tiny/resolve/${COMMIT}/config.json`) {
      res.end(BODY)
    } else {
      res.statusCode = 404 // the site: not listed
      res.end()
    }
  })
  await new Promise((r) => server.listen(0, '127.0.0.1', r))
  t.after(() => server.close())
  const url = `http://127.0.0.1:${server.address().port}`
  process.env.PF_API = url
  process.env.HF_ENDPOINT = url
  process.env.PF_NO_RESCUE = '1'
  const dir = mkdtempSync(join(tmpdir(), 'pf-node-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))

  const { Client } = createRequire(import.meta.url)('../index.js')
  const pf = new Client({ hfToken: '', hfCache: join(dir, 'hub'), cacheDir: join(dir, 'pf'), useSwarm: false })
  const events = []
  const out = await pf.download({ repo: 'org/tiny' }, (e) => events.push(e))
  assert.equal(out.commit, COMMIT)
  assert.equal(out.files[0].source, 'hugging_face')
  assert.deepEqual(readFileSync(out.files[0].local), BODY)
  // Events are queued to the JS thread; let the queue drain.
  await new Promise((r) => setImmediate(r))
  assert.equal(events[0].kind, 'plan')
  assert.ok(events.some((e) => e.kind === 'file_done'))
  assert.equal(await pf.get('org/tiny', 'config.json'), out.files[0].local)
})
