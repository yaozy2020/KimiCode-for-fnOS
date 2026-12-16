'use strict'

// Only the bundled, pinned parser and rule templates are loaded as code/data.
// The verified npm entry point is read from stdin and is never imported here.
const { parse } = require(process.argv[2])
const options = { ecmaVersion: 'latest', sourceType: 'module' }

function pattern(kind, text) {
  switch (kind) {
    case 'method': return parse(`class Sample { ${text} }`, options).body[0].body.body
    case 'props': return parse(`({ ${text} })`, options).body[0].expression.properties
    case 'block': return parse(`async function sample() { ${text} }`, options).body[0].body.body
    case 'expression': return [parse(`(${text})`, options).body[0].expression]
    default: throw new Error('Unexpected patch kind')
  }
}

// Compare complete syntax, including literal spelling, operators and array
// lengths. Acorn omits comments but accounts for line-sensitive JS semantics.
function equal(left, right) {
  if (left === right) return true
  if (!left || !right || typeof left !== 'object' || typeof right !== 'object') return false
  if (left.type !== right.type || left.length !== right.length) return false
  const keys = Object.keys(left)
  return keys.length === Object.keys(right).length && keys.every(key =>
    key === 'start' || key === 'end' || (Object.hasOwn(right, key) && equal(left[key], right[key])))
}

function locate(source, templates) {
  const rules = templates.map(([kind, text]) => ({kind, nodes: pattern(kind, text), hits: []}))
  const groups = new Map()
  for (const rule of rules) {
    const key = rule.nodes[0].type
    if (!groups.has(key)) groups.set(key, [])
    groups.get(key).push(rule)
  }

  function inspect(node, siblings, index, context) {
    const matches = groups.get(node.type)
    if (matches) {
      for (const rule of matches) {
        if (rule.kind !== context && rule.kind !== 'expression') continue
        const { nodes, hits } = rule
        if (hits.length >= 2 || !equal(nodes[0], node)) continue
        if (!nodes.every((expected, i) => i === 0 || equal(expected, siblings[index + i]))) continue
        const last = nodes.length === 1 ? node : siblings[index + nodes.length - 1]
        hits.push([node.start, last.end])
      }
    }
    for (const key of Object.keys(node)) {
      const child = node[key]
      if (!child || typeof child !== 'object') continue
      if (Array.isArray(child)) {
        let kind
        if (node.type === 'BlockStatement' && key === 'body') kind = 'block'
        if (node.type === 'ClassBody' && key === 'body') kind = 'method'
        if (node.type === 'ObjectExpression' && key === 'properties') kind = 'props'
        for (let i = 0; i < child.length; i++) {
          if (child[i]?.type) inspect(child[i], child, i, kind)
        }
      } else if (child.type) {
        inspect(child)
      }
    }
  }

  // Acorn appends each top-level statement to the supplied Program. Consume
  // each tree immediately instead of retaining the whole multi-MB bundle.
  const body = []
  body.push = statement => { inspect(statement); return 0 }
  parse(source, { ...options, program: { start: 0, body } })

  // JS indexes UTF-16 code units. Return UTF-8 offsets so the installer can
  // splice the original bytes, preserving all unmodified text exactly.
  const offsets = new Map()
  let cursor = 0, bytes = 0
  for (const pos of rules.flatMap(rule => rule.hits.flat()).sort((a, b) => a - b)) {
    bytes += Buffer.byteLength(source.slice(cursor, pos))
    offsets.set(pos, bytes)
    cursor = pos
  }
  return rules.map(rule => rule.hits.map(([start, end]) => [offsets.get(start), offsets.get(end)]))
}

try {
  const source = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(require('node:fs').readFileSync(0))
  process.stdout.write(JSON.stringify(locate(source, JSON.parse(process.argv[3]))))
} catch {
  // Parser exceptions can contain snippets of the upstream source.
  process.exitCode = 1
}
