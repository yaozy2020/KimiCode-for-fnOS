"""Install the official stable Kimi engine in the package account's private directory."""
import base64
import ctypes
import ctypes.util
import errno
import hashlib
import json
import importlib.util
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import urllib.error
import urllib.request
from urllib.parse import urlsplit

OFFICIAL = 'https://code.kimi.com/kimi-code/'
OFFICIAL_HOSTS = {'code.kimi.com', 'cdn.kimi.com'}
MAX_DOWNLOAD = 160 * 1024 * 1024
MAX_MANIFEST = 128 * 1024
MAX_BINARY = 360 * 1024 * 1024
DOWNLOAD_TIMEOUT = 30
SYNTAX_MATCH_TIMEOUT = 180
RUN_VERSION_TIMEOUT = 60
STABLE = re.compile(r'[0-9]{1,5}\.[0-9]{1,5}\.[0-9]{1,5}')
OFFICIAL_ID = re.compile(r'(' + STABLE.pattern + r')-o(?:1|2)(?:-(node|native))?')
NPM_HOSTS = {'registry.npmjs.org'}
MIRROR_HOSTS = {'registry.npmmirror.com', 'cdn.npmmirror.com'}
HEX = re.compile(r'[a-f0-9]{64}')
ARTIFACT = re.compile(r'[A-Za-z0-9][A-Za-z0-9._-]{0,128}')
WEB = re.compile(r'web/(?:index\.html|boot\.js|favicon\.ico|assets/[a-zA-Z0-9_.-]+\.(?:css|js|png|ttf|woff2?))')
WORKTREE_MARKER = 'FNOS_WORKTREE_ADAPTATION'
ACORN = Path(__file__).resolve().with_name('acorn.cjs')
BINDING = 'environmentId: planned === void 0 ? body.environment_id : LOCAL_ENVIRONMENT_ID'
ENV_CWD = 'environmentCwd: body.environment_cwd'
WORKTREE_BINDINGS = [
    ('block', '''\t\tif (value.worktree !== void 0 && value.environment_id !== void 0) ctx.addIssue({
\t\t\tcode: "custom",
\t\t\tmessage: "worktree cannot be combined with environment_id",
\t\t\tpath: ["worktree"]
\t\t});''', '\t\t// FNOS_WORKTREE_ADAPTATION: the managed fnos environment supports worktrees.'),
    ('props', f'workDir, {BINDING}, {ENV_CWD}, mainAgentBinding', '''workDir,
\t\t\t\tenvironmentId: body.environment_id,
\t\t\t\tenvironmentCwd: body.environment_cwd,
\t\t\t\tmainAgentBinding: planned === void 0 ? mainAgentBinding : void 0'''),
    ('block', '''\t\t\t\tconst currentEnvId = (await this.readMetaFromDisk(sessionId))?.environmentId ?? summary?.environmentId;
\t\t\t\tif (currentEnvId !== void 0 && currentEnvId !== "local") throw new Error2(ErrorCodes$1.REQUEST_INVALID, `Session "${sessionId}" runs in remote environment "${currentEnvId}" and cannot be moved to a local worktree`, { details: {
\t\t\t\t\tsessionId,
\t\t\t\t\tenvironmentId: currentEnvId
\t\t\t\t} });
\t\t\t\tconst nextEnv = sessionEnvironment(LOCAL_ENVIRONMENT_ID, opts.environmentCwd);
\t\t\t\tconst nextWorkDir = this.sessionWorkDir(opts.workDir, nextEnv);
\t\t\t\tawait this.requireReadableCwd({
\t\t\t\t\tenvironmentId: LOCAL_ENVIRONMENT_ID,
\t\t\t\t\tcwd: nextWorkDir
\t\t\t\t});''', '''\t\t\t\tconst currentEnvId = (await this.readMetaFromDisk(sessionId))?.environmentId ?? summary?.environmentId;
\t\t\t\tconst nextEnvironmentCwd = currentEnvId !== void 0 && currentEnvId !== "local" ? opts.environmentCwd ?? opts.workDir : opts.environmentCwd;
\t\t\t\tconst nextEnv = sessionEnvironment(currentEnvId ?? LOCAL_ENVIRONMENT_ID, nextEnvironmentCwd);
\t\t\t\tconst nextWorkDir = this.sessionWorkDir(opts.workDir, nextEnv);
\t\t\t\tawait this.requireReadableCwd({
\t\t\t\t\tenvironmentId: currentEnvId ?? LOCAL_ENVIRONMENT_ID,
\t\t\t\t\tcwd: nextWorkDir
\t\t\t\t});'''),
    ('expression', 'oldMeta.environmentCwd === opts.environmentCwd', 'oldMeta.environmentCwd === nextEnvironmentCwd'),
    ('props', 'nextEnvironmentCwd: opts.environmentCwd', 'nextEnvironmentCwd'),
    ('props', '''\t\t\t\t\tcwd: nextWorkDir,
\t\t\t\t\tenvironmentCwd: opts.environmentCwd''', '''\t\t\t\t\tcwd: nextWorkDir,
\t\t\t\t\tenvironmentCwd: nextEnvironmentCwd'''),
    ('props', '''\t\t\t\t\t\tenvironmentId: oldMeta.environmentId,
\t\t\t\t\t\tenvironmentCwd: opts.environmentCwd''', '''\t\t\t\t\t\tenvironmentId: oldMeta.environmentId,
\t\t\t\t\t\tenvironmentCwd: nextEnvironmentCwd'''),
    ('props', 'ensureMainAgent: body.environment_id !== void 0 && body.environment_id !== "local"',
     'ensureMainAgent: planned === void 0 && body.environment_id !== void 0 && body.environment_id !== "local"'),
]

BUSY_CHECK = '''\t\t\t\tif (snapshot.state === "running" || snapshot.activeTurnId !== void 0 || snapshot.turn !== void 0 || snapshot.queue.length > 0 || snapshot.hasPendingRequests) throw new Error2(ErrorCodes$1.TURN_AGENT_BUSY, `Session "${sessionId}" cannot be moved while a turn or queued message is pending`, { details: {
\t\t\t\t\tsessionId,
\t\t\t\t\tagentId: agent.agentId
\t\t\t\t} });'''
WORKTREE_PENDING_29 = [
    ('method', '''\t\thasPendingRequests() {
\t\t\tif (this.disposing) return false;
\t\t\treturn this.pendingSubmissions.length > 0 || this.pendingNotifications.length > 0 || this.pendingReminders.length > 0 || (this.loop?.state.inbox.normal.length ?? 0) > 0 || (this.loop?.state.inbox.notify.length ?? 0) > 0 || (this.loop?.state.inbox.remind.length ?? 0) > 0 || (this.loop?.state.completionPending ?? false) || (this.loop?.state.resetting ?? false) || this.loop !== void 0 && this.loop.state.status !== "idle";
\t\t}''', '''\t\tpendingDiagnostics() {
\t\t\treturn { submissions: this.pendingSubmissions.length, notifications: this.pendingNotifications.length, reminders: this.pendingReminders.length, normal: this.loop?.state.inbox.normal.length ?? 0, notify: this.loop?.state.inbox.notify.length ?? 0, remind: this.loop?.state.inbox.remind.length ?? 0, completionPending: this.loop?.state.completionPending ?? false, resetting: this.loop?.state.resetting ?? false, status: this.loop?.state.status };
\t\t}
\t\tpendingRemindersSnapshot() {
\t\t\treturn [...this.pendingReminders];
\t\t}
\t\thasPendingRequests() {
\t\t\tif (this.disposing) return false;
\t\t\treturn this.pendingSubmissions.length > 0 || this.pendingNotifications.length > 0 || this.pendingReminders.length > 0 || (this.loop?.state.inbox.normal.length ?? 0) > 0 || (this.loop?.state.inbox.notify.length ?? 0) > 0 || (this.loop?.state.inbox.remind.length ?? 0) > 0 || (this.loop?.state.completionPending ?? false) || (this.loop?.state.resetting ?? false) || this.loop !== void 0 && this.loop.state.status !== "idle";
\t\t}'''),
    ('block', BUSY_CHECK, '''\t\t\t\tconst pending = agentHandle.accessor.get(IAgentLoopService).pendingDiagnostics();
\t\t\t\tconst onlyReminders = pending.reminders > 0 && pending.submissions === 0 && pending.notifications === 0 && pending.normal === 0 && pending.notify === 0 && pending.remind === 0 && !pending.completionPending && !pending.resetting && (pending.status === void 0 || pending.status === "idle");
\t\t\t\tif (snapshot.state === "running" || snapshot.activeTurnId !== void 0 || snapshot.turn !== void 0 || snapshot.queue.length > 0 || snapshot.hasPendingRequests && !onlyReminders) throw new Error2(ErrorCodes$1.TURN_AGENT_BUSY, `Session "${sessionId}" cannot be moved while a turn or queued message is pending`, { details: {
\t\t\t\t\tsessionId,
\t\t\t\t\tagentId: agent.agentId
\t\t\t\t} });'''),
    ('block', '''\t\t\t\tthis.assertSessionIdleForMove(sessionId, oldHandle);''', '''\t\t\t\tconst pendingReminderAgents = [];
\t\t\t\tfor (const agent of oldHandle.accessor.get(IAgentLifecycleService).list()) {
\t\t\t\t\tconst handle = oldHandle.accessor.get(IAgentLifecycleService).handleOf(agent.agentId);
\t\t\t\t\tconst loop = handle?.accessor.get(IAgentLoopService);
\t\t\t\t\tif (loop?.pendingDiagnostics().reminders > 0) pendingReminderAgents.push({ agentId: agent.agentId, messages: loop.pendingRemindersSnapshot() });
\t\t\t\t}
\t\t\t\tthis.assertSessionIdleForMove(sessionId, oldHandle);'''),
    ('block', '''\t\t\t\tawait this.trackWorktreeRelocation(oldWorkDir, nextWorkDir, relocated).catch(() => void 0);''', '''\t\t\t\tfor (const pending of pendingReminderAgents) relocated.accessor.get(IAgentLifecycleService).handleOf(pending.agentId)?.accessor.get(IAgentLoopService).remind(...pending.messages);
\t\t\t\tawait this.trackWorktreeRelocation(oldWorkDir, nextWorkDir, relocated).catch(() => void 0);'''),
]

# 2.10 drains mailbox reminders into history on close. Replaying them as in
# 2.9 would duplicate entries. Only exclude reminders from the move check.
MAILBOX_PENDING = '''\t\thasPendingWork(state) {
\t\t\tif (!this.open()) return false;
\t\t\tif (state.status !== "idle" || state.pendingContinue !== void 0) return true;
\t\t\tif (this.durable.unfinished !== void 0 || this.hasPendingCompletions || this.completionHandoff) return true;
\t\t\tif (this.mailbox.hasTrigger) return true;
\t\t\treturn !this.held && this.mailbox.hasReminders;
\t\t}'''
MAILBOX_REQUESTS = '''\t\thasPendingRequests() {
\t\t\tif (this.disposing) return false;
\t\t\treturn this.loop.state.hasPendingWork;
\t\t}'''
MAILBOX_CLOSE = '''\t\t\t\t\tthis.loop.flushReminders();
\t\t\t\t\tawait this.loop.close();
\t\t\t\t\tawait this.turns.drain();
\t\t\t\t\tawait this.journal.settled();'''
WORKTREE_PENDING_210 = [
    ('method', MAILBOX_PENDING, MAILBOX_PENDING.replace('hasPendingWork(state)', 'hasPendingWork(state, includeReminders = true)')
                                               .replace('return !this.held', 'return includeReminders && !this.held')),
    ('method', MAILBOX_REQUESTS, MAILBOX_REQUESTS + '''
\t\thasBlockingRequestsForMove() {
\t\t\tconst loop = this.loop;
\t\t\treturn this.disposing || !loop.open() || loop.state.resetting || loop.hasPendingWork(loop.actor.state, false);
\t\t}'''),
    ('block', BUSY_CHECK, BUSY_CHECK.replace('snapshot.hasPendingRequests',
        'agentHandle.accessor.get(IAgentLoopService).hasBlockingRequestsForMove()')),
    ('block', MAILBOX_CLOSE, None),
    ('props', 'hasPendingWork: this.hasPendingWork(this.actor.state)', None),
]

MAIN_REBIND = '''await mainHandle.accessor.get(IAgentEnvironmentBindingService).rebindLocalWorkDir({
\t\t\t\t\t\tcwd: input.nextEnvironmentCwd,
\t\t\t\t\t\toriginCwd: relocation.originCwd,
\t\t\t\t\t\tpendingBaseline: relocation.pendingBaseline
\t\t\t\t\t});'''
COLD_RESTORE = '''await this.appendColdAgentLocalBinding(sessionId, agentId, agentId === "main" ? {
\t\t\t\tcwd: oldMeta.environmentCwd,
\t\t\t\toriginCwd: input.relocation.previousOriginCwd ?? null,
\t\t\t\tpendingBaseline: input.relocation.previousPendingBaseline ?? null
\t\t\t} : { cwd: oldMeta.environmentCwd })'''
COLD_BINDING = '''async appendColdAgentLocalBinding(sessionId, agentId, binding) {
\t\t\tconst bindingRecord = {
\t\t\t\ttype: EnvironmentSetBinding.type,
\t\t\t\ttime: Date.now(),
\t\t\t\tagentId,
\t\t\t\tenvironmentId: LOCAL_ENVIRONMENT_ID,
\t\t\t\t...binding.cwd === void 0 ? {} : { cwd: binding.cwd },
\t\t\t\t...binding.originCwd === void 0 ? {} : { originCwd: binding.originCwd },
\t\t\t\t...binding.pendingBaseline === void 0 ? {} : { pendingBaseline: binding.pendingBaseline }
\t\t\t};
\t\t\tawait this.appendRecordToColdAgentLog(sessionId, agentId, bindingRecord, {
\t\t\t\tcreateIfEmpty: false,
\t\t\t\tcheckReaderVersion: false
\t\t\t});
\t\t}'''
WORKTREE_RELOCATION = [
    ('props', 'failedEnvironmentCwd: opts.environmentCwd', 'failedEnvironmentCwd: nextEnvironmentCwd'),
    ('block', MAIN_REBIND, MAIN_REBIND.replace('.rebindLocalWorkDir(',
        '.rebindWorkDir(input.oldMeta.environmentId ?? LOCAL_ENVIRONMENT_ID, ')),
    ('block', 'if (subHandle !== void 0) await subHandle.accessor.get(IAgentEnvironmentBindingService).rebindLocalWorkDir({ cwd: input.nextEnvironmentCwd });',
     'if (subHandle !== void 0) await subHandle.accessor.get(IAgentEnvironmentBindingService).rebindWorkDir(input.oldMeta.environmentId ?? LOCAL_ENVIRONMENT_ID, { cwd: input.nextEnvironmentCwd });'),
    ('block', 'await this.appendColdAgentLocalBinding(input.sessionId, agentId, { cwd: input.nextEnvironmentCwd });',
     'await this.appendColdAgentLocalBinding(input.sessionId, agentId, { cwd: input.nextEnvironmentCwd }, input.oldMeta.environmentId ?? LOCAL_ENVIRONMENT_ID);'),
    ('expression', COLD_RESTORE, COLD_RESTORE[:-1] + ', oldMeta.environmentId ?? LOCAL_ENVIRONMENT_ID)'),
    ('method', '''\t\tasync rebindLocalWorkDir(input) {
\t\t\tconst next = {
\t\t\t\tenvironmentId: LOCAL_ENVIRONMENT_ID,
\t\t\t\tcwd: input.cwd
\t\t\t};
\t\t\tawait this.dispatcher.dispatch(new EnvironmentSetBinding({
\t\t\t\tagentId: this.scopeContext.agentId,
\t\t\t\tenvironmentId: LOCAL_ENVIRONMENT_ID,
\t\t\t\tcwd: input.cwd,
\t\t\t\toriginCwd: input.originCwd,
\t\t\t\tpendingBaseline: input.pendingBaseline
\t\t\t}));
\t\t\tthis.state.set(environmentBindingKey, next);
\t\t\tthis.applySessionWorkDir(next);
\t\t\tthis.changeEmitter.fire(next);
\t\t\treturn next;
\t\t}''', '''\t\tasync rebindWorkDir(environmentId, input) {
\t\t\tconst next = {
\t\t\t\tenvironmentId,
\t\t\t\tcwd: input.cwd
\t\t\t};
\t\t\tawait this.dispatcher.dispatch(new EnvironmentSetBinding({
\t\t\t\tagentId: this.scopeContext.agentId,
\t\t\t\tenvironmentId,
\t\t\t\tcwd: input.cwd,
\t\t\t\toriginCwd: input.originCwd,
\t\t\t\tpendingBaseline: input.pendingBaseline
\t\t\t}));
\t\t\tthis.state.set(environmentBindingKey, next);
\t\t\tthis.applySessionWorkDir(next);
\t\t\tthis.changeEmitter.fire(next);
\t\t\treturn next;
\t\t}
\t\tasync rebindLocalWorkDir(input) {
\t\t\treturn this.rebindWorkDir(LOCAL_ENVIRONMENT_ID, input);
\t\t}'''),
    ('method', COLD_BINDING, COLD_BINDING.replace('agentId, binding) {',
        'agentId, binding, environmentId = LOCAL_ENVIRONMENT_ID) {').replace(
            'environmentId: LOCAL_ENVIRONMENT_ID,', 'environmentId,')),
]


WORKTREE_REPLACEMENTS = WORKTREE_BINDINGS + WORKTREE_PENDING_29 + WORKTREE_RELOCATION
WORKTREE_MAILBOX_REPLACEMENTS = WORKTREE_BINDINGS + WORKTREE_PENDING_210 + WORKTREE_RELOCATION

# 2.10.1 removed the environment fields and the session binding endpoint
# from KAP. Restore the contract before evaluating optional Worktree edits.
CREATE_SCHEMA = """sessionCreateSchema = object$1({
    title: string$1().min(1).optional(),
    cwd: string$1().min(1).optional().meta({ deprecated: true }),
    metadata: sessionMetadataSchema.partial().optional(),
    agent_config: sessionAgentConfigPartialSchema.extend({ profile: string$1().min(1).optional() }).optional(),
    workspace_id: workspaceIdSchema.optional(),
    workspace_root: string$1().min(1).optional(),
    worktree: worktreeSetupRequestSchema.optional()
}).superRefine((value, ctx) => {
    if (value.agent_config?.tower_mode === true) ctx.addIssue({
        code: "custom",
        message: "tower_mode cannot be enabled while creating a session; enable it through the session profile afterwards",
        path: ["agent_config", "tower_mode"]
    });
});"""
CREATE_WITH_ENVIRONMENT = CREATE_SCHEMA.replace('    worktree:', '''    environment_id: string$1().min(1).optional(),
    environment_cwd: string$1().min(1).optional(),
    worktree:''').replace('    if (value.agent_config', WORKTREE_BINDINGS[0][1] + '''
    if (value.environment_cwd !== void 0 && value.environment_id === void 0) ctx.addIssue({
        code: "custom",
        message: "environment_cwd requires environment_id",
        path: ["environment_cwd"]
    });
    if (value.agent_config''')
PROFILE_REGISTRATION = 'app.post(updateProfileRoute.path, updateProfileRoute.options, updateProfileRoute.handler);'
ENVIRONMENT_ROUTE = PROFILE_REGISTRATION + '''
    const fnosEnvironmentRoute = defineRoute({
        method: "GET",
        path: "/sessions/{session_id}/environment",
        params: sessionIdParamSchema$2,
        success: { data: object$1({ environment_id: string$1(), cwd: string$1().optional() }) },
        errors: { [ErrorCode.SESSION_NOT_FOUND]: {}, ...sessionConflictErrors },
        description: "Read the current main agent environment binding",
        tags: ["sessions"]
    }, async (req, reply) => {
        try {
            const agent = await resolveMainAgent(core, req.params.session_id);
            const binding = agent.accessor.get(IAgentEnvironmentBindingService).current;
            reply.send(okEnvelope({ environment_id: binding.environmentId, cwd: binding.cwd }, req.id));
        } catch (error) {
            sendMappedError$2(reply, req, error);
        }
    });
    app.get(fnosEnvironmentRoute.path, fnosEnvironmentRoute.options, fnosEnvironmentRoute.handler);'''
ENVIRONMENT_BINDINGS_2101 = [
    ('block', CREATE_SCHEMA, CREATE_WITH_ENVIRONMENT),
    ('props', 'workspace_id: workspaceIdSchema, workspace_root: string$1().optional(), cwd: string$1(), title: string$1()',
     'workspace_id: workspaceIdSchema, workspace_root: string$1().optional(), environment_id: string$1().optional(), '
     'environment_cwd: string$1().optional(), cwd: string$1(), title: string$1()'),
    ('props', 'workspaceId: planned?.workspaceId ?? workspaceId, workDir, environmentId: LOCAL_ENVIRONMENT_ID, mainAgentBinding, clientKind',
     f'workspaceId: planned?.workspaceId ?? workspaceId, workDir, {BINDING}, {ENV_CWD}, mainAgentBinding, '
     'ensureMainAgent: body.environment_id !== void 0 && body.environment_id !== "local", clientKind'),
    ('props', 'workspace_id: fields.projectId, workspace_root: fields.workspaceRoot, cwd, title: fields.title ?? ""',
     'workspace_id: fields.projectId, workspace_root: fields.workspaceRoot, environment_id: fields.environmentId, '
     'environment_cwd: fields.environmentCwd, cwd, title: fields.title ?? ""'),
    ('block', PROFILE_REGISTRATION, ENVIRONMENT_ROUTE),
    ('block', 'const environment = sessionEnvironment(opts.environmentId, opts.environmentCwd); '
              'const workDir = this.sessionWorkDir(opts.workDir, environment);', None),
    ('block', 'const session = await resumeSessionById(core.accessor, sessionId); '
              'if (session === void 0) throw new Error2(ErrorCodes$1.SESSION_NOT_FOUND, `session ${sessionId} does not exist`); '
              'return ensureMainAgent(session);', None),
]

# A suspended task is still blocking even when only reminders are in the mailbox.
MAILBOX_REQUESTS_2101 = '''hasPendingRequests() {
    if (this.disposing) return false;
    if (this.loop.state.hasPendingWork) return true;
    for (const barrier of this.suspensionBarriers) if (barrier.hasPendingWork()) return true;
    return false;
}'''
MOVE_REQUESTS_2101 = MAILBOX_REQUESTS_2101 + '''
    hasBlockingRequestsForMove() {
        const loop = this.loop;
        if (this.disposing || !loop.open() || loop.state.resetting || loop.hasPendingWork(loop.actor.state, false)) return true;
        for (const barrier of this.suspensionBarriers) if (barrier.hasPendingWork()) return true;
        return false;
    }'''
WORKTREE_MAILBOX_2101_REPLACEMENTS = [
    (kind, old, new) if old != MAILBOX_REQUESTS else ('method', MAILBOX_REQUESTS_2101, MOVE_REQUESTS_2101)
    for kind, old, new in WORKTREE_MAILBOX_REPLACEMENTS
]

EXEC_SERVER_TIMEOUT_2110 = (
    'block',
    'const timeoutMs = options.initializeTimeoutMs ?? 1e4;',
    'const timeoutMs = options.initializeTimeoutMs ?? 6e4;',
)


def syntax_matches(source, rules, node):
    helper = Path(__file__).resolve().with_name('worktree-match.cjs')
    templates = json.dumps([(kind, old) for kind, old, _ in rules])
    result = subprocess.run([
        node, '--max-old-space-size=192', '--permission', '--allow-fs-read=' + str(helper),
        '--allow-fs-read=' + str(ACORN), helper, ACORN, templates,
    ], input=source, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=SYNTAX_MATCH_TIMEOUT,
        env={'PATH': '/usr/bin:/bin'})
    if result.returncode != 0:
        raise ValueError('JavaScript parser failed')
    matches = json.loads(result.stdout)
    if not isinstance(matches, list) or len(matches) != len(rules):
        raise ValueError('invalid parser response')
    for hits in matches:
        if not isinstance(hits, list) or any(
            not isinstance(pair, list) or len(pair) != 2 or any(type(n) is not int for n in pair)
            or not 0 <= pair[0] < pair[1] <= len(source) for pair in hits
        ):
            raise ValueError('invalid parser range')
        if len(hits) > 1:
            raise ValueError('worktree adaptation anchor is missing or ambiguous')
    return matches


def apply_replacements(source, rules, matches):
    edits = sorted((hits[0][0], hits[0][1], new) for hits, (_, _, new) in zip(matches, rules)
                   if hits and new is not None)
    cursor = 0
    parts = []
    for start, end, new in edits:
        replacement = new.lstrip().encode()
        if replacement.startswith(b'//'):
            if not re.compile(rb'\s*if\b').match(source, end):
                replacement = b'; ' + replacement
            if source[end:end + 1] not in (b'\r', b'\n'):
                replacement += b'\n'
        parts.extend((source[cursor:start], replacement))
        cursor = end
    parts.append(source[cursor:])
    return b''.join(parts)


def prepare_npm_source(source, version, engine_id, node):
    numeric = tuple(map(int, version.split('.')))
    if numeric < (2, 9, 0):
        if source.count(b'environmentId: body.environment_id') != 1:
            raise ValueError('legacy environment adaptation anchor is missing or ambiguous')
        return source, None, engine_id
    if WORKTREE_MARKER.encode() in source:
        raise ValueError('worktree adaptation anchor is missing or ambiguous')

    if numeric >= (2, 10, 1):
        if b'/sessions/{session_id}/environment' in source:
            raise ValueError('environment adaptation anchor is missing or ambiguous')
        matches = syntax_matches(source, ENVIRONMENT_BINDINGS_2101, node)
        if not all(matches):
            raise ValueError('environment adaptation anchor is missing or ambiguous')
        check_disjoint(matches)
        source = apply_replacements(source, ENVIRONMENT_BINDINGS_2101, matches)
    source, adaptation, engine_id = prepare_worktree_source(source, version, engine_id, node)
    if version == '2.11.0' and engine_id.startswith(version + '-o2-node'):
        rules = [EXEC_SERVER_TIMEOUT_2110]
        matches = syntax_matches(source, rules, node)
        if not all(matches):
            raise ValueError('exec-server timeout adaptation anchor is missing or ambiguous')
        check_disjoint(matches)
        source = apply_replacements(source, rules, matches)
    return source, adaptation, engine_id


def check_disjoint(matches):
    ranges = sorted(hits[0] for hits in matches if hits)
    if any(current[0] < previous[1] for previous, current in zip(ranges, ranges[1:])):
        raise ValueError('worktree adaptation anchor is missing or ambiguous')


def prepare_worktree_source(source, version, engine_id, node):
    # Require unique properties and their adjacency in the same object, even
    # in basic mode. Only these three read-only checks overlap worktree edits.
    core = [('props', old, None) for old in (BINDING, ENV_CWD, f'{BINDING}, {ENV_CWD}')]
    numeric = tuple(map(int, version.split('.')))
    if numeric >= (2, 10, 1):
        rules = WORKTREE_MAILBOX_2101_REPLACEMENTS
    else:
        rules = WORKTREE_MAILBOX_REPLACEMENTS if numeric >= (2, 10, 0) else WORKTREE_REPLACEMENTS
    matches = syntax_matches(source, core + rules, node)
    if not all(matches[:len(core)]):
        raise ValueError('environment adaptation anchor is missing or ambiguous')
    optional = matches[len(core):]
    check_disjoint(optional)
    if not all(optional):
        if engine_id not in (version + '-o1-node', version + '-o2-node'):
            raise ValueError('worktree adaptation anchor is missing or ambiguous')
        return source, None, engine_id + '-basic'
    return apply_replacements(source, rules, optional), 'fnos-worktree-v1', engine_id


CURRENT_STAGE = 'prepare'


def set_phase(name):
    global CURRENT_STAGE
    CURRENT_STAGE = name


def failure_payload(error):
    # Never serialize exception text: URLs, headers, paths and external
    # subprocess output can contain sensitive data.
    if isinstance(error, NodeRuntimeError):
        code = error.reason
    elif isinstance(error, PermissionError):
        code = 'permission_denied'
    elif isinstance(error, OSError) and error.errno == errno.ENOSPC:
        code = 'disk_full'
    elif isinstance(error, (TimeoutError, subprocess.TimeoutExpired)):
        code = 'operation_timeout'
    elif isinstance(error, urllib.error.URLError):
        code = 'network_error'
    elif isinstance(error, ValueError):
        message = str(error)
        if 'anchor is missing or ambiguous' in message:
            code = 'adaptation_unsupported'
        elif message == 'Kimi 2.9 needs Node.js 24.16 or newer':
            code = 'node_required'
        elif any(word in message for word in ['digest mismatch', 'checksum mismatch', 'integrity mismatch']):
            code = 'integrity_mismatch'
        elif message.startswith('baseline web') or message.startswith('incomplete baseline web'):
            code = 'baseline_unavailable'
        elif message == 'npm package requires external dependencies':
            code = 'npm_dependencies_required'
        elif message == 'release already installed with another identity':
            code = 'installed_conflict'
        else:
            code = 'invalid_artifact'
    elif isinstance(error, subprocess.SubprocessError):
        code = 'version_check_failed' if CURRENT_STAGE == 'version' else 'subprocess_failed'
    else:
        code = 'installer_failed'
    return {'error': {'code': code, 'stage': CURRENT_STAGE}}


def validate_download_url(url, hosts):
    parts = urlsplit(url)
    if (
        parts.scheme != 'https'
        or parts.username is not None
        or parts.password is not None
        or parts.hostname is None
        or parts.hostname not in hosts
    ):
        raise ValueError('download source is not allowed')


class DownloadRedirectHandler(urllib.request.HTTPRedirectHandler):
    def __init__(self, hosts):
        super().__init__()
        self.hosts = hosts

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        validate_download_url(newurl, self.hosts)
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def download(url, output, limit, hosts):
    validate_download_url(url, hosts)
    opener = urllib.request.build_opener(DownloadRedirectHandler(hosts))
    with opener.open(url, timeout=DOWNLOAD_TIMEOUT) as response, output.open('wb') as dest:
        validate_download_url(response.geturl(), hosts)
        while chunk := response.read(1024 * 1024):
            if dest.tell() + len(chunk) > limit:
                raise ValueError('size limit')
            dest.write(chunk)


def load_zstd():
    for name in ('libzstd.so.1', 'libzstd.so'):
        try:
            return ctypes.CDLL(name)
        except OSError:
            pass
    library = ctypes.util.find_library('zstd')
    if library:
        try:
            return ctypes.CDLL(library)
        except OSError:
            pass
    raise ValueError('official engine downloads need the system libzstd')


class InBuffer(ctypes.Structure):
    _fields_ = [('src', ctypes.c_void_p), ('size', ctypes.c_size_t), ('pos', ctypes.c_size_t)]


class OutBuffer(ctypes.Structure):
    _fields_ = [('dst', ctypes.c_void_p), ('size', ctypes.c_size_t), ('pos', ctypes.c_size_t)]


def expand_zstd(source, dest, limit):
    lib = load_zstd()
    lib.ZSTD_createDCtx.restype = ctypes.c_void_p
    lib.ZSTD_freeDCtx.argtypes = [ctypes.c_void_p]
    lib.ZSTD_decompressStream.argtypes = [ctypes.c_void_p, ctypes.POINTER(OutBuffer), ctypes.POINTER(InBuffer)]
    lib.ZSTD_decompressStream.restype = ctypes.c_size_t
    lib.ZSTD_isError.argtypes = [ctypes.c_size_t]
    lib.ZSTD_isError.restype = ctypes.c_uint
    context = lib.ZSTD_createDCtx()
    if not context:
        raise ValueError('libzstd context allocation failed')
    input_buffer = ctypes.create_string_buffer(1024 * 1024)
    output_buffer = ctypes.create_string_buffer(1024 * 1024)
    total = 0
    try:
        with source.open('rb') as reader, dest.open('xb') as writer:
            incoming = InBuffer(None, 0, 0)
            end = False
            frame_done = False
            while True:
                if not end:
                    data = reader.read(len(input_buffer))
                    if data:
                        # A finished frame followed by more bytes starts the
                        # next frame of a concatenated stream.
                        frame_done = False
                        input_buffer[: len(data)] = data
                        incoming = InBuffer(ctypes.cast(input_buffer, ctypes.c_void_p), len(data), 0)
                    else:
                        end = True
                        incoming = InBuffer(None, 0, 0)
                while incoming.pos < incoming.size or end:
                    out = OutBuffer(ctypes.cast(output_buffer, ctypes.c_void_p), len(output_buffer), 0)
                    result = lib.ZSTD_decompressStream(context, ctypes.byref(out), ctypes.byref(incoming))
                    if lib.ZSTD_isError(result):
                        raise ValueError('official artifact is not valid zstd')
                    if out.pos:
                        total += out.pos
                        if total > limit:
                            raise ValueError('official artifact exceeds the size limit')
                        writer.write(memoryview(output_buffer)[: out.pos])
                    if result == 0:
                        frame_done = True
                    if end:
                        if frame_done:
                            return total
                        if out.pos == 0:
                            raise ValueError('official artifact is truncated')
    finally:
        lib.ZSTD_freeDCtx(context)


def catalog(temp, runtime=None):
    if runtime not in (None, 'node', 'native'):
        raise ValueError('unknown runtime')
    entry = official_entry(temp)
    if runtime:
        entry = dict(entry, id=entry['id'] + '-' + runtime, runtime=runtime)
    try:
        history = official_history(temp, runtime, entry['version'])
    except Exception:
        # 老版本目录取不到时退回最新稳定版，稍后可重新获取目录。
        history = []
    items = [entry] + history
    if runtime == 'node':
        items = [dict(item, id='2.11.0-o2-node') if item['version'] == '2.11.0' else item for item in items]
    return items


def official_entry(temp):
    source = temp / 'latest'
    download(OFFICIAL + 'latest.json', source, 64 * 1024, OFFICIAL_HOSTS)
    meta = json.loads(source.read_text())
    if not isinstance(meta, dict) or meta.get('schemaVersion') != 1:
        raise ValueError('unsupported official feed schema')
    version = meta.get('version')
    if not isinstance(version, str) or not STABLE.fullmatch(version):
        raise ValueError('invalid official stable version')
    return {
        'id': version + '-o1',
        'version': version,
        'device_login': False,
        'source': 'official',
    }


def official_history(temp, runtime, current):
    # 老版本目录来自 npm 官方 packument，不用手动填；安装时仍按各版本官方摘要校验。
    path = temp / 'packument.json'
    download('https://registry.npmjs.org/@moonshot-ai/kimi-code', path, 16 * 1024 * 1024, NPM_HOSTS)
    meta = json.loads(path.read_text())
    versions = meta.get('versions') if isinstance(meta, dict) else None
    if not isinstance(versions, dict) or not versions:
        raise ValueError('official package history is unavailable')
    tags = meta.get('dist-tags') if isinstance(meta.get('dist-tags'), dict) else {}
    latest = tags.get('latest')
    # 只取正式版本：预发布（如 2.8.0-canary）不解析、不出现在目录里。
    stable = [version for version in versions if STABLE.fullmatch(version)]
    ordered = sorted(stable, key=lambda v: tuple(int(part) for part in v.split('.')), reverse=True)
    if latest in stable:
        # dist-tags.latest 移到最前，但不重复插入。
        ordered = [latest] + [version for version in ordered if version != latest]
    items = []
    for version in ordered:
        if version == current:
            continue
        # Older npm releases require an external dependency tree; this installer
        # intentionally accepts self-contained verified artifacts only.
        if runtime == 'node' and tuple(map(int, version.split('.'))) < (2, 8, 0):
            continue
        item = {'id': version + '-o1', 'version': version, 'device_login': False, 'source': 'official'}
        if runtime:
            item = dict(item, id=item['id'] + '-' + runtime, runtime=runtime)
        items.append(item)
    # 老版本最多列出 5 个，避免把版本目录撑成好几页。
    return items[:5]


def sha256_file(path):
    digest = hashlib.sha256()
    with path.open('rb') as file:
        while chunk := file.read(1024 * 1024):
            digest.update(chunk)
    return digest.hexdigest()


def node_environment():
    candidates = []
    if shutil.which('node'):
        candidates.append(Path(shutil.which('node')))
    candidates.extend([Path('/usr/local/bin/node'), Path('/usr/bin/node'),
                       Path('/var/apps/nodejs_v24/target/bin/node')])
    candidates.extend(sorted(Path('/').glob('vol*/@appcenter/nodejs_v24/bin/node')))
    seen = set()
    reason = 'node_missing'
    for candidate in candidates:
        try:
            program = candidate.resolve(strict=True)
            if program in seen or not program.is_file():
                continue
            seen.add(program)
            if not os.access(program, os.X_OK):
                reason = 'node_permission'
                continue
            version = subprocess.check_output([program, '--version'], timeout=10, stderr=subprocess.PIPE).decode().strip()
            match = re.fullmatch(r'v([0-9]+)\.([0-9]+)\.([0-9]+)', version)
            if not match:
                reason = 'node_probe_failed'
                continue
            if tuple(map(int, match.groups())) >= (24, 16, 0):
                return {'available': True, 'path': str(program), 'version': version, 'reason': None}
            reason = 'node_version'
        except FileNotFoundError:
            continue
        except PermissionError:
            reason = 'node_permission'
        except (OSError, ValueError, subprocess.SubprocessError):
            reason = 'node_probe_failed'
    return {'available': False, 'path': None, 'version': None, 'reason': reason}


class NodeRuntimeError(ValueError):
    def __init__(self, reason):
        super().__init__('Kimi 2.9 needs Node.js 24.16 or newer')
        self.reason = reason


def node_program():
    environment = node_environment()
    if environment['available']:
        return Path(environment['path'])
    raise NodeRuntimeError(environment['reason'])


def run_version(binary, temp):
    set_phase('version')
    with tempfile.TemporaryDirectory(dir=temp) as home:
        return subprocess.check_output([binary, '--version'], env={'PATH':'/usr/bin:/bin','HOME':home,'KIMI_CODE_HOME':home,'KIMI_CODE_NO_AUTO_UPDATE':'1'}, timeout=RUN_VERSION_TIMEOUT).decode().strip()


def baseline_root():
    root = os.environ.get('KIMICODE_BASELINE_WEB')
    if not root or len(root) > 4096:
        raise ValueError('baseline web is not configured for official engines')
    source = Path(root)
    try:
        info = source.stat(follow_symlinks=False)
    except OSError as error:
        raise ValueError('baseline web is not available') from error
    if not stat.S_ISDIR(info.st_mode):
        raise ValueError('baseline web is not a directory')
    return source


def copy_baseline_web(stage):
    set_phase('baseline')
    source = baseline_root()
    names = set()
    total = 0
    for parent, directories, files in os.walk(source):
        here = Path(parent)
        for name in directories:
            if (here / name).is_symlink():
                raise ValueError('baseline web contains symlinks')
        directories[:] = sorted(directories)
        for name in sorted(files):
            path = here / name
            if path.is_symlink() or not path.is_file():
                raise ValueError('baseline web contains non-regular files')
            member = 'web/' + path.relative_to(source).as_posix()
            if not WEB.fullmatch(member):
                raise ValueError('unexpected baseline web file')
            size = path.stat().st_size
            if size < 1 or total + size > MAX_BINARY:
                raise ValueError('invalid baseline web size')
            names.add(member)
            if len(names) > 1000:
                raise ValueError('baseline web has too many files')
            dest = stage / member
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(path, dest)
            dest.chmod(0o400)
            total += size
    if not {'web/index.html', 'web/boot.js'} <= names:
        raise ValueError('incomplete baseline web')


def publish(stage, root, meta):
    set_phase('publish')
    target = root / meta['id']
    if target.exists():
        installed = json.loads((target / 'engine.json').read_text())
        # Transport is provenance, not engine identity. Never rewrite an
        # existing install's origin when the same verified package is fetched
        # through another source.
        identity = {key: value for key, value in meta.items() if key != 'download_source'}
        previous = {key: value for key, value in installed.items() if key != 'download_source'}
        if previous != identity:
            raise ValueError('release already installed with another identity')
        return installed
    else:
        subprocess.run(['sync','-f',str(stage)],check=True)
        stage.rename(target)
        subprocess.run(['sync','-f',str(root)],check=True)
    return meta


def extract_package(archive, stage):
    members = archive.getmembers()
    total = 0
    if len(members) > 2000:
        raise ValueError('too many files in official npm package')
    for member in members:
        path = Path(member.name)
        if (
            path.is_absolute()
            or not member.name.startswith('package/')
            or '..' in path.parts
            or member.issym()
            or member.islnk()
            or member.isdev()
            or member.mode & 0o7000
        ):
            raise ValueError('unsafe member in official npm package')
        if member.isfile():
            total += member.size
            if total > MAX_BINARY:
                raise ValueError('official npm package is too large after extraction')
    archive.extractall(stage)


def install_native(engine_id, root, temp):
    version = OFFICIAL_ID.fullmatch(engine_id).group(1)
    set_phase('manifest')
    manifest_path = temp / 'manifest'
    download(OFFICIAL + 'binaries/' + version + '/manifest.json', manifest_path, MAX_MANIFEST, OFFICIAL_HOSTS)
    manifest = json.loads(manifest_path.read_text())
    if not isinstance(manifest, dict) or manifest.get('version') != version:
        raise ValueError('unexpected official manifest')
    platforms = manifest.get('platforms')
    platform = platforms.get('linux-x64') if isinstance(platforms, dict) else None
    if not isinstance(platform, dict):
        raise ValueError('official manifest has no linux-x64 build')
    checksum = platform.get('checksum')
    compressed = platform.get('zstd')
    if not isinstance(compressed, dict) or not isinstance(checksum, str) or not HEX.fullmatch(checksum):
        raise ValueError('invalid official artifact digest')
    artifact = platform.get('filename')
    compressed_file = compressed.get('file')
    compressed_digest = compressed.get('sha256')
    if (
        not isinstance(artifact, str)
        or not ARTIFACT.fullmatch(artifact)
        or not isinstance(compressed_file, str)
        or not ARTIFACT.fullmatch(compressed_file)
        or not isinstance(compressed_digest, str)
        or not HEX.fullmatch(compressed_digest)
    ):
        raise ValueError('invalid official artifact identity')
    payload = temp / 'binary.zst'
    set_phase('payload')
    download(OFFICIAL + 'binaries/' + version + '/' + compressed_file, payload, MAX_DOWNLOAD, OFFICIAL_HOSTS)
    set_phase('integrity')
    if sha256_file(payload) != compressed_digest:
        raise ValueError('compressed official artifact digest mismatch')
    set_phase('extract')
    stage = temp / 'engine'
    stage.mkdir(mode=0o700)
    binary = stage / 'kimi'
    expand_zstd(payload, binary, MAX_BINARY)
    binary.chmod(0o500)
    set_phase('binary_integrity')
    if sha256_file(binary) != checksum:
        raise ValueError('official binary checksum mismatch')
    if run_version(binary, temp) != version:
        raise ValueError('official binary version mismatch')
    meta = {
        'abi': 1,
        'binary_sha256': checksum,
        'device_login': False,
        'id': engine_id,
        'platform': 'linux-x64',
        'runtime': 'native',
        'download_source': 'official',
        'source': 'official',
        'version': version,
    }
    (stage / 'engine.json').write_text(json.dumps(meta, sort_keys=True))
    return publish(stage, root, meta)


def install_official(engine_id, root, temp, source=None):
    match = OFFICIAL_ID.fullmatch(engine_id)
    if not match:
        raise ValueError('invalid official engine identity')
    version, runtime = match.groups()
    if '-o2' in engine_id and (version != '2.11.0' or runtime != 'node'):
        raise ValueError('unsupported adaptation revision for this runtime')
    allowed = {'node': (None, 'npmjs', 'npmmirror'), 'native': (None, 'official'), None: (None,)}
    if source not in allowed[runtime]:
        raise ValueError('download source does not match runtime')
    if runtime == 'native':
        return install_native(engine_id, root, temp)
    if runtime == 'node' and tuple(map(int, version.split('.'))) < (2, 8, 0):
        raise ValueError('npm package requires external dependencies')
    set_phase('baseline')
    baseline_root()
    set_phase('node')
    try:
        node = node_program()
    except ValueError:
        if runtime is not None:
            raise
        return install_native(engine_id, root, temp)
    source = source or 'npmjs'
    hosts = NPM_HOSTS
    metadata_path = temp / 'package.json'
    set_phase('metadata')
    download(f'https://registry.npmjs.org/@moonshot-ai/kimi-code/{version}', metadata_path, 16 * 1024 * 1024, hosts)
    metadata = json.loads(metadata_path.read_text())
    dist = metadata.get('dist') if isinstance(metadata, dict) else None
    integrity = dist.get('integrity') if isinstance(dist, dict) else None
    tarball = dist.get('tarball') if isinstance(dist, dict) else None
    if metadata.get('version') != version or not isinstance(integrity, str) or not isinstance(tarball, str):
        raise ValueError('invalid official npm package metadata')
    algorithm, separator, encoded = integrity.partition('-')
    if algorithm != 'sha512' or not separator:
        raise ValueError('unsupported official npm package integrity')
    expected = base64.b64decode(encoded, validate=True)
    if len(expected) != 64:
        raise ValueError('invalid official npm package digest')
    # Even with a mirror selected, official metadata remains the trust root.
    validate_download_url(tarball, NPM_HOSTS)
    if source == 'npmmirror':
        tarball = f'https://registry.npmmirror.com/@moonshot-ai/kimi-code/-/kimi-code-{version}.tgz'
        hosts = MIRROR_HOSTS
    payload = temp / 'kimi-code.tgz'
    set_phase('payload')
    download(tarball, payload, MAX_DOWNLOAD, hosts)
    set_phase('integrity')
    if hashlib.sha512(payload.read_bytes()).digest() != expected:
        raise ValueError('official npm package integrity mismatch')
    set_phase('extract')
    stage = temp / 'engine'
    stage.mkdir(mode=0o700)
    with tarfile.open(payload, 'r:gz') as archive:
        extract_package(archive, stage)
    main = stage / 'package' / 'dist' / 'main.mjs'
    set_phase('adaptation')
    original = main.read_bytes()
    adapted, adaptation, engine_id = prepare_npm_source(original, version, engine_id, node)
    if adapted != original:
        main.write_bytes(adapted)
    binary = stage / 'kimi'
    binary.write_text(f'''#!/bin/sh
exec "{node}" "$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)/package/dist/main.mjs" "$@"
''')
    binary.chmod(0o500)
    if run_version(binary, temp) != version:
        raise ValueError('official npm package version mismatch')
    copy_baseline_web(stage)
    meta = {
        'abi': 1,
        **({'adaptation': adaptation} if adaptation else {}),
        'binary_sha256': sha256_file(main),
        'device_login': False,
        'id': engine_id,
        'package_integrity': integrity,
        'platform': 'linux-x64',
        'runtime': 'node',
        'download_source': source,
        'source': 'official',
        'version': version,
    }
    (stage / 'engine.json').write_text(json.dumps(meta, sort_keys=True))
    return publish(stage, root, meta)


def main():
    operation, root, *args = sys.argv[1:]
    root = Path(root)
    os.umask(0o077)
    with tempfile.TemporaryDirectory(dir=root) as temporary:
        temp = Path(temporary)
        if operation == 'environment' and not args:
            spec = importlib.util.spec_from_file_location('runtime_environment', Path(__file__).with_name('runtime-environment.py'))
            module = importlib.util.module_from_spec(spec)
            spec.loader.exec_module(module)
            result = module.report(os.environ.get('KIMICODE_SANDBOX'), root)
            result['node_installer'] = node_environment()
        elif operation == 'catalog' and len(args) <= 1:
            result = catalog(temp, args[0] if args else None)
        elif operation == 'download' and 1 <= len(args) <= 2:
            result = install_official(args[0], root, temp, args[1] if len(args) == 2 else None)
        else:
            raise ValueError('unknown action')
        print(json.dumps(result))


if __name__ == '__main__':
    try:
        main()
    except Exception as error:
        print(json.dumps(failure_payload(error)), flush=True)
        sys.exit(1)
