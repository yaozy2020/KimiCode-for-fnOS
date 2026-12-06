import type { Status } from './api'

export type SetupStep = 0 | 1 | 2
export type SetupStatus = Pick<Status, 'engine_installed' | 'projects' | 'service' | 'workspace_available'>

export function getSetupStep(status: SetupStatus): SetupStep | null {
  if (!status.engine_installed) return 0
  if (!status.projects.length || !status.projects.every(project => project.authorized && project.writable)) return 1
  if (!status.workspace_available || status.service !== 'running') return 2
  return null
}
