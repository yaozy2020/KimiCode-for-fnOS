// 控制台当前视图的判定（纯函数，便于用 node:test 直接回归）。

export type ConsoleView = 'engines' | 'overview' | 'device' | 'project' | 'providers' | 'logs' | 'waiting' | 'unavailable'
export type ConsoleRequestedView = 'overview' | 'device' | 'project' | 'providers' | 'logs' | 'engines'

export interface ConsoleViewInput {
  hasStatus: boolean
  hasStatusError: boolean
  requestedView: ConsoleRequestedView
  navigated: boolean
  setupStep: number | null
}

/**
 * 状态接口拿不到（如 503）时仍然允许进入日志页：
 * 管理日志来自独立接口、渲染不依赖 status，而这正是排查
 * 「为什么获取不到状态」时唯一可看的入口。其余视图在状态不可用期间保持原样。
 */
export function resolveConsoleView(input: ConsoleViewInput): ConsoleView {
  if (!input.hasStatus) {
    if (input.requestedView === 'logs') return 'logs'
    return input.hasStatusError ? 'unavailable' : 'waiting'
  }
  if (!input.navigated) {
    if (input.setupStep === 0) return 'engines'
    if (input.setupStep === 1) return 'project'
  }
  return input.requestedView
}
