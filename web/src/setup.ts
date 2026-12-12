import type { Status } from './api'

export type SetupStep = 0 | 1 | 2
export type SetupStatus = Pick<Status, 'engine_installed' | 'projects' | 'service' | 'workspace_available' | 'setup_completed'>

export function getSetupStep(status: SetupStatus): SetupStep | null {
  if (!status.engine_installed) return 0
  if (!status.projects.length || !status.projects.every(project => project.authorized && project.writable)) return 1
  if (!status.workspace_available) return 2
  // 引导完成后不再因为服务停止而重复提示；真正缺版本、缺工作区或工作台不可用时才重新出现。
  if (status.service !== 'running' && !status.setup_completed) return 2
  return null
}
