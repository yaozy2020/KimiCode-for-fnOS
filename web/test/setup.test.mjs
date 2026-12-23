import assert from 'node:assert/strict'
import test from 'node:test'
import { getSetupStep } from '../src/setup.ts'

const project = { path: '/vol1/project', authorized: true, writable: true }

function state(overrides = {}) {
  return {
    engine_installed: true,
    projects: [project],
    service: 'running',
    workspace_available: true,
    ...overrides,
  }
}

test('未启用版本时停留在安装步骤', () => {
  assert.equal(getSetupStep(state({ engine_installed: false, projects: [] })), 0)
})

test('启用版本且没有工作区时进入授权步骤', () => {
  assert.equal(getSetupStep(state({ projects: [] })), 1)
})

test('全部授权失效或目录不可写时返回授权步骤', () => {
  assert.equal(getSetupStep(state({ projects: [{ ...project, authorized: false }] })), 1)
  assert.equal(getSetupStep(state({ projects: [{ ...project, writable: false }] })), 1)
})

test('仍有有效工作区时不因单个失效目录退回授权引导', () => {
  const partial = [project, { ...project, path: '/vol1/missing', writable: false }]
  assert.equal(getSetupStep(state({ projects: partial, service: 'stopped' })), 2)
  assert.equal(getSetupStep(state({ projects: partial, service: 'running' })), null)
  assert.equal(getSetupStep(state({ projects: partial, service: 'stopped', setup_completed: true })), null)
})

test('工作区就绪但服务未运行时进入启动步骤', () => {
  assert.equal(getSetupStep(state({ service: 'stopped' })), 2)
  assert.equal(getSetupStep(state({ service: 'starting' })), 2)
})

test('工作台不可用时不宣称设置完成', () => {
  assert.equal(getSetupStep(state({ workspace_available: false })), 2)
})

test('引导完成后服务停止不再重复提示', () => {
  assert.equal(getSetupStep(state({ service: 'stopped', setup_completed: true })), null)
  assert.equal(getSetupStep(state({ service: 'starting', setup_completed: true })), null)
})

test('引导完成后缺版本、缺工作区或工作台不可用仍会重新出现', () => {
  assert.equal(getSetupStep(state({ engine_installed: false, projects: [], setup_completed: true })), 0)
  assert.equal(getSetupStep(state({ projects: [], setup_completed: true })), 1)
  assert.equal(getSetupStep(state({ workspace_available: false, setup_completed: true })), 2)
})

test('版本、工作区和服务均就绪后结束引导', () => {
  assert.equal(getSetupStep(state()), null)
})
