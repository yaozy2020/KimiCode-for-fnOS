import assert from 'node:assert/strict'
import test from 'node:test'
import { resolveConsoleView } from '../src/viewRouting.ts'

function input(overrides = {}) {
  return {
    hasStatus: true,
    hasStatusError: false,
    requestedView: 'overview',
    navigated: true,
    setupStep: null,
    ...overrides,
  }
}

test('状态 503 时可进入日志页（不依赖 status）', () => {
  assert.equal(resolveConsoleView(input({ hasStatus: false, hasStatusError: true, requestedView: 'logs' })), 'logs')
  assert.equal(resolveConsoleView(input({ hasStatus: false, hasStatusError: true, navigated: false, requestedView: 'logs' })), 'logs')
})

test('状态 503 时其他视图仍停在不可用提示', () => {
  assert.equal(resolveConsoleView(input({ hasStatus: false, hasStatusError: true, requestedView: 'overview' })), 'unavailable')
  assert.equal(resolveConsoleView(input({ hasStatus: false, hasStatusError: true, requestedView: 'engines' })), 'unavailable')
  assert.equal(resolveConsoleView(input({ hasStatus: false, hasStatusError: true, requestedView: 'project' })), 'unavailable')
})

test('状态尚未返回且无错误时保持等待，日志页除外', () => {
  assert.equal(resolveConsoleView(input({ hasStatus: false, hasStatusError: false, requestedView: 'overview' })), 'waiting')
  assert.equal(resolveConsoleView(input({ hasStatus: false, hasStatusError: false, requestedView: 'logs' })), 'logs')
})

test('未主动导航时按引导步骤落位', () => {
  assert.equal(resolveConsoleView(input({ navigated: false, setupStep: 0 })), 'engines')
  assert.equal(resolveConsoleView(input({ navigated: false, setupStep: 1 })), 'project')
  assert.equal(resolveConsoleView(input({ navigated: false, setupStep: 2 })), 'overview')
})

test('已导航时尊重请求视图', () => {
  assert.equal(resolveConsoleView(input({ requestedView: 'providers' })), 'providers')
  assert.equal(resolveConsoleView(input({ requestedView: 'logs' })), 'logs')
  assert.equal(resolveConsoleView(input({ requestedView: 'overview', setupStep: 0 })), 'overview')
})
