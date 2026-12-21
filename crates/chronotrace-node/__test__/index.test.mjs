import { test } from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createRequire } from 'node:module'

const ct = createRequire(import.meta.url)('../index.js')
const dir = mkdtempSync(join(tmpdir(), 'ctrace-node-'))
const req = (i, args) => Buffer.from(JSON.stringify({ jsonrpc: '2.0', id: i, method: 'tools/call',
  params: { name: 'search', arguments: args, _meta: { 'io.modelcontextprotocol/protocolVersion': ct.MCP_PROTOCOL_VERSION } } }))

test('write, read, verify, time travel', () => {
  const p = join(dir, 'a.ctrace')
  const w = new ct.TraceWriter(p)
  for (let i = 0; i < 30; i++) {
    w.append('request', 'mcp', 'tools/call:search', req(i, { q: `q${i}` }), { corr: i, tsNs: BigInt(i) })
    w.append('response', 'mcp', 'tools/call:search', Buffer.from(`{"jsonrpc":"2.0","id":${i},"result":{}}`), { dir: 's2c', corr: i, tsNs: BigInt(i + 1) })
  }
  const s = w.finish()
  assert.equal(s.events, 60)
  const r = new ct.TraceReader(p)
  assert.equal(r.length, 60)
  assert.equal(r.root, s.root)
  assert.ok(r.verify().ok)
  const e = r.get(20)
  assert.equal(e.corr, 10)
  assert.equal(typeof e.tsNs, 'bigint')
  assert.equal(JSON.parse(e.payload.toString()).params.arguments.q, 'q10')
  assert.equal(JSON.parse(r.exportOtlp()).resourceSpans[0].scopeSpans[0].spans.length, 30)
})

test('cassette replay returns recorded bytes and detects divergence', () => {
  const p = join(dir, 'c.ctrace')
  const rec = ct.Cassette.record(p, true)
  rec.recordCall('llm:test', 'm', Buffer.from('{"x":1}'), Buffer.from('{"y":2}'))
  rec.finish()
  const rep = ct.Cassette.replay(p)
  assert.equal(rep.lookup('llm:test', 'm', Buffer.from('{"x":1}')).response.toString(), '{"y":2}')
  const rep2 = ct.Cassette.replay(p)
  assert.throws(() => rep2.lookup('llm:test', 'm', Buffer.from('{"x":2}')), /CHRONOTRACE_DIVERGENCE/)
})

test('fork and parity', () => {
  const a = join(dir, 'a.ctrace'), c = join(dir, 'fork.ctrace')
  const f = ct.TraceWriter.fork(a, 10, c)
  f.append('mark', 'mark', 'ablation', Buffer.from('{}'), { dir: 'internal' })
  f.finish()
  assert.equal(new ct.TraceReader(c).length, 11)
  assert.equal(ct.parity(a, c).firstDivergence, 10)
})

test('cross-language root matches Rust and Python', () => {
  const p = join(dir, 'x.ctrace')
  const w = new ct.TraceWriter(p)
  const o = (dir, t) => ({ dir, corr: 7, handle: 'h_1', tsNs: BigInt(t) })
  w.append('request', 'mcp', 'tools/call:search', Buffer.from('{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"search","arguments":{"handle":"h_1"}}}'), o('c2s', 1000))
  w.append('notification', 'mcp', 'tools/call:search', Buffer.from('{"jsonrpc":"2.0","method":"notifications/progress","params":{"progress":1}}'), o('s2c', 1001))
  w.append('response', 'mcp', 'tools/call:search', Buffer.from('{"jsonrpc":"2.0","id":7,"result":{"resultType":"complete"}}'), o('s2c', 1002))
  assert.equal(w.finish().root, '3f2659f3ef76360da600cd65799c63fa323cd55a2a5f26a400eb3f5bd5acc218')
})
