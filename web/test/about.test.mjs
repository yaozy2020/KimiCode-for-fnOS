import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import { en } from '../src/locales/en.ts'
import { zhCN } from '../src/locales/zh-CN.ts'

test('中英文词典键完全一致', () => {
  assert.deepEqual(Object.keys(en).sort(), Object.keys(zhCN).sort())
})

test('关于弹窗反馈群号与 manifest 一致', () => {
  const manifest = readFileSync(new URL('../../app/manifest', import.meta.url), 'utf8')
  const groupInManifest = manifest.match(/QQ 群\s*(\d+)/)?.[1]
  assert.ok(groupInManifest, 'manifest desc 应声明反馈 QQ 群')
  const source = readFileSync(new URL('../src/views/AboutDialog.vue', import.meta.url), 'utf8')
  assert.ok(source.includes(`const feedbackGroup = '${groupInManifest}'`))
})
