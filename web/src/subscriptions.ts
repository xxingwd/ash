import { createSignal } from 'solid-js';
import { rpc, RpcError, type RpcClient } from './rpc';
import type {
  Change,
  Scope,
  Project,
  Session,
  Branch,
  ItemPosition,
  ItemGroup,
  DebugTurnsParams,
  DebugItemsParams,
  DebugItemDetailParams,
  DebugTurnPage,
  ItemPage,
  ItemDetail,
  TimelineParams,
  TimelinePage,
  GroupItemsParams,
  ItemDetailParams,
} from './protocol';
import { facts, SessionDirectory, type ScopeFacts } from './state';

type Observation = {
  token: number;
  scope: Scope;
  users: number;
  contentUsers: number;
  contentStarted?: boolean;
  registered?: boolean;
  id?: string;
  pending?: Promise<void>;
  failure?: Error;
  failed?: boolean;
  projects?: Project[];
  version: number;
  metadata?: Promise<void>;
  root?: string;
  changedSessions: Set<string>;
  sessionReads?: Promise<void>;
};
type ProjectRead = {
  result: Promise<Project>;
  invalidated?: true;
};
type MemberRead = {
  users: number;
  pending: Promise<void>;
};
type DetailDemand = {
  key: string;
  observed: string;
  sessionId: string;
  itemId: string;
  branch: string;
  users: number;
  version: number;
  pending?: {
    identity: string;
    scope: object | undefined;
    targetScope: object | undefined;
    result: Promise<ItemDetail | undefined>;
  };
};
/** The controller and bound panels share scopes and restore the same desired observations. */
export class Subscriptions {
  private readonly desired = new Map<string, Observation>();
  private generation = 0;
  private readonly projectReads = new Map<string, ProjectRead>();
  private readonly memberReads = new Map<string, MemberRead>();
  private serial = 0;
  targetBranchScope: (sessionId: string) => object | undefined = () => undefined;
  private readonly detailDemands = new Map<string, DetailDemand>();
  detailError: (error: unknown) => void = () => {};
  private readonly processReads = new Map<
    string,
    {
      scope: object | undefined;
      targetScope: object | undefined;
      readers: Set<() => boolean>;
      promise: Promise<TimelinePage | ItemPage>;
    }
  >();
  processVersion: (owner: string, turnId: string) => number = () => 0;
  processStamp: (observed: string) => number = () => 0;
  timelinePage: (sessionId: string, branchId: string, page: TimelinePage, stamp: number) => void = () => {};
  groupPage: (sessionId: string, branchId: string, page: ItemPage, stamp: number) => void = () => {};
  private readonly status = createSignal(0);
  private publish() {
    this.status[1]((version) => version + 1);
  }
  isReady(scope: Scope) {
    this.status[0]();
    const observation = this.desired.get(JSON.stringify(scope));
    return !!observation?.id && !observation.pending && !observation.failure;
  }
  isFailed(scope: Scope) {
    this.status[0]();
    return !!this.desired.get(JSON.stringify(scope))?.failed;
  }
  sessionFailure(sessionId: string) {
    this.status[0]();
    const key = JSON.stringify({ kind: 'session', session_id: sessionId });
    return this.desired.get(key)?.failure;
  }
  retrySession(sessionId: string) {
    const key = JSON.stringify({ kind: 'session', session_id: sessionId });
    const observation = this.desired.get(key);
    if (!this.client.connected || !observation?.failure) return;
    observation.failure = undefined;
    void this.ensure(key, observation).catch(() => {}); // The current observation owns the failure.
    this.publish();
  }
  released: (sessionId: string, cache: boolean) => void = () => {};
  opened: (sessionId: string) => void = () => {};
  ready: (sessionId: string) => void = () => {};
  interrupted: (sessionId: string) => void = () => {};
  metadata: (value: ScopeFacts) => void = () => {};
  change: (event: Change) => void = () => {};
  selectedBranch: (sessionId: string) => string | undefined = () => undefined;
  constructor(
    private readonly client: RpcClient,
    readonly directory = new SessionDirectory(),
  ) {}
  retain(scope: Scope, content = true) {
    const key = JSON.stringify(scope);
    let observation = this.desired.get(key);
    if (!observation) {
      observation = {
        scope,
        users: 0,
        contentUsers: 0,
        version: 0,
        token: ++this.serial,
        changedSessions: new Set(),
      };
      this.desired.set(key, observation);
    }
    observation.users++;
    const sessionId = scope.kind === 'session' && content ? scope.session_id : undefined;
    if (sessionId) observation.contentUsers++;
    const current = observation;
    let released = false;
    const ensure = () => {
      const pending = this.ensure(key, current);
      if (sessionId && current.registered && !current.contentStarted) {
        current.contentStarted = true;
        this.opened(sessionId);
        if (!current.pending && current.id) this.ready(sessionId);
      }
      return content
        ? pending
        : pending.then(() => (current.root ? this.memberReads.get(current.root)?.pending : undefined));
    };
    return {
      get ready() {
        return released ? Promise.resolve() : ensure();
      },
      get projects() {
        return current.projects;
      },
      release: () => {
        if (released) return;
        released = true;
        if (sessionId && --current.contentUsers === 0 && current.contentStarted) {
          current.contentStarted = false;
          this.released(sessionId, true);
        }
        if (--current.users === 0) this.retire(key, current);
      },
    };
  }
  retainCollaboration(sessionId: string) {
    return this.retain({ kind: 'session', session_id: sessionId }, false);
  }
  observesContent(sessionId: string) {
    return !!this.desired.get(JSON.stringify({ kind: 'session', session_id: sessionId }))?.contentStarted;
  }
  forgetSession(id: string) {
    const key = JSON.stringify({ kind: 'session', session_id: id });
    const observation = this.desired.get(key);
    if (observation) this.retire(key, observation);
    for (const demand of this.detailDemands.values())
      if (demand.sessionId === id || demand.observed === id) this.detailDemands.delete(demand.key);
    this.directory.existingContent(id)?.details.clear();
  }
  private retire(key: string, observation: Observation) {
    if (this.desired.get(key) !== observation) return;
    this.desired.delete(key);
    if (observation.scope.kind === 'session' && observation.contentStarted) {
      this.released(observation.scope.session_id, true);
    }
    if (observation.root) {
      const members = this.memberReads.get(observation.root);
      if (members && --members.users === 0) this.memberReads.delete(observation.root);
    }
    this.publish();
    if (observation.registered && this.client.connected)
      void this.client.unsubscribe(observation.scope).catch(() => {});
  }
  reset(reason: 'disconnect' | 'dispose' = 'disconnect') {
    this.generation++;
    this.projectReads.clear();
    this.memberReads.clear();
    for (const lease of this.detailDemands.values()) {
      lease.version++;
      lease.pending = undefined;
    }
    this.directory.resetDetails(reason === 'dispose');
    for (const observation of this.desired.values()) {
      observation.id = undefined;
      observation.registered = false;
      observation.pending = undefined;
      observation.metadata = undefined;
      observation.root = undefined;
      observation.changedSessions.clear();
      observation.sessionReads = undefined;
      observation.version++;
      observation.failure = undefined;
      observation.failed = false;
      observation.projects = undefined;
      if (observation.scope.kind === 'session' && observation.contentStarted) {
        observation.contentStarted = false;
        const id = observation.scope.session_id;
        if (reason === 'disconnect') this.interrupted(id);
        else this.released(id, false);
      }
    }
    this.publish();
  }
  private readMembers(observation: Observation) {
    const scope = observation.scope;
    if (scope.kind !== 'session') return;
    const root = this.directory.sessions.get(scope.session_id)?.root_id;
    if (!root) return;
    const current = this.memberReads.get(root);
    if (observation.root !== root) {
      observation.root = root;
      if (current) current.users++;
    }
    if (current) return current.pending;
    const known = [...this.directory.sessions.values()].filter((row) => row.root_id === root);
    const previous = new Map(known.map((row) => [row.id, row]));
    const members: MemberRead = {
      users: [...this.desired.values()].filter((member) => member.root === root).length,
      pending: this.client
        .call<Session[]>('session/collaboration', { session_id: scope.session_id })
        .then((rows) => {
          if (this.memberReads.get(root) !== members) return;
          const sessions = rows.filter((row) => this.directory.sessions.get(row.id) === previous.get(row.id));
          this.metadata({ scope, projects: [], sessions, branches: [], rowsOnly: true });
          const present = new Set(rows.map((row) => row.id));
          for (const row of known)
            if (!present.has(row.id) && this.directory.sessions.get(row.id) === row)
              this.change({ kind: 'session_deleted', session_id: row.id });
        })
        .catch((error) => {
          if (this.memberReads.get(root) !== members) return;
          this.memberReads.delete(root);
          this.detailError(error);
        }),
    };
    this.memberReads.set(root, members);
    return members.pending;
  }
  private queueSessionRead(key: string, observation: Observation, sessionId: string) {
    observation.changedSessions.add(sessionId);
    if (!observation.id || observation.sessionReads) return;
    const generation = this.generation;
    const valid = () => generation === this.generation && this.desired.get(key) === observation;
    const pending = Promise.resolve()
      .then(async () => {
        await observation.pending;
        await observation.metadata;
        const root = observation.root && this.memberReads.get(observation.root);
        if (root) await root.pending;
        const scope = observation.scope;
        while (valid() && observation.changedSessions.size) {
          const id = observation.changedSessions.values().next().value!;
          observation.changedSessions.delete(id);
          try {
            const session = await this.client.call<Session>('session/read', { session_id: id });
            if (
              valid() &&
              (scope.kind === 'project'
                ? session.project_id === scope.project_id && !session.parent_id
                : session.root_id === observation.root)
            )
              this.metadata({ scope, projects: [], sessions: [session], branches: [], rowsOnly: true });
          } catch (error) {
            if (!valid()) return;
            if (error instanceof RpcError && error.kind === 'NotFound')
              this.change({ kind: 'session_deleted', session_id: id });
            else this.detailError(error);
          }
        }
      })
      .catch((error) => {
        if (valid()) this.detailError(error);
      })
      .finally(() => {
        if (observation.sessionReads !== pending) return;
        observation.sessionReads = undefined;
        const dirty = observation.changedSessions.values().next().value;
        if (valid() && observation.id && dirty) this.queueSessionRead(key, observation, dirty);
      });
    observation.sessionReads = pending;
  }
  identity(sessionId: string) {
    this.status[0]();
    const observation = this.desired.get(JSON.stringify({ kind: 'session', session_id: sessionId }));
    return this.client.connected && observation ? `${this.generation}/${observation.token}` : undefined;
  }
  debugTurns(sessionId: string, branchId: string | null, before: string | null) {
    return this.client.call<DebugTurnPage>('session/debugTurns', {
      session_id: sessionId,
      branch_id: branchId,
      before,
    } satisfies DebugTurnsParams);
  }
  debugItems(sessionId: string, branchId: string | null, turnId: string, position: ItemPosition) {
    return this.client.call<ItemPage>('session/debugItems', {
      session_id: sessionId,
      branch_id: branchId,
      turn_id: turnId,
      position,
    } satisfies DebugItemsParams);
  }
  debugItemDetail(sessionId: string, branchId: string | null, itemId: string) {
    return this.client.call<ItemDetail>('session/debugItemDetail', {
      session_id: sessionId,
      branch_id: branchId,
      item_id: itemId,
    } satisfies DebugItemDetailParams);
  }
  retainDetail(observed: string, sessionId: string, itemId: string) {
    const branch = this.selectedBranch(sessionId);
    const key = JSON.stringify([observed, sessionId, branch, itemId]);
    let demand = this.detailDemands.get(key);
    if (!demand && branch) {
      demand = { key, observed, sessionId, itemId, branch, users: 0, version: 0 };
      this.detailDemands.set(key, demand);
    }
    const current = demand;
    if (current) current.users++;
    const unpin = branch ? this.directory.content(sessionId).details.retain(branch, itemId) : undefined;
    let released = false;
    return {
      load: () =>
        released
          ? Promise.resolve(undefined)
          : current
            ? this.loadDetail(current)
            : Promise.reject(new RpcError('目标分支不可用')),
      release: () => {
        if (released) return;
        released = true;
        unpin?.();
        if (!current || --current.users) return;
        if (this.detailDemands.get(key) === current) this.detailDemands.delete(key);
      },
    };
  }
  detailChanged(sessionId: string, itemId: string) {
    this.directory.existingContent(sessionId)?.details.invalidate(itemId);
    for (const demand of this.detailDemands.values()) {
      if (demand.sessionId !== sessionId || demand.itemId !== itemId) continue;
      demand.version++;
      void this.loadDetail(demand).catch(this.detailError);
    }
  }
  detailRemoved(sessionId: string, itemId: string) {
    for (const demand of this.detailDemands.values()) {
      if (demand.sessionId !== sessionId || demand.itemId !== itemId) continue;
      this.detailDemands.delete(demand.key);
    }
    this.directory.existingContent(sessionId)?.details.dropItem(itemId);
  }
  private loadDetail(demand: DetailDemand) {
    const { observed, sessionId, branch, itemId } = demand;
    if (!demand.users || this.detailDemands.get(demand.key) !== demand)
      return Promise.reject(new RpcError('详情读取已撤销'));
    if (this.selectedBranch(sessionId) !== branch) return Promise.reject(new RpcError('目标分支已变化'));
    const identity = this.identity(observed);
    if (!identity) return Promise.reject(new RpcError('会话观察尚未就绪'));
    const scope = this.directory.existingContent(observed)?.sessionScope;
    const targetScope = this.targetBranchScope(sessionId);
    const previous = demand.pending;
    if (previous?.identity === identity && previous.scope === scope && previous.targetScope === targetScope)
      return previous.result;
    const details = this.directory.content(sessionId).details;
    const cached = details.fresh(branch, itemId);
    if (cached) return Promise.resolve(cached);
    const valid = () =>
      this.detailDemands.get(demand.key) === demand &&
      demand.users > 0 &&
      this.identity(observed) === identity &&
      this.directory.existingContent(observed)?.sessionScope === scope &&
      this.targetBranchScope(sessionId) === targetScope &&
      this.selectedBranch(sessionId) === branch;
    const pending = (async () => {
      for (;;) {
        const version = demand.version;
        let detail: ItemDetail;
        try {
          detail = await this.client.call<ItemDetail>('session/itemDetail', {
            observed_session_id: observed,
            session_id: sessionId,
            branch_id: branch,
            item_id: itemId,
          } satisfies ItemDetailParams);
        } catch (error) {
          if (!valid()) {
            if (!demand.users) return;
            throw new RpcError('观察或分支已变化');
          }
          if (version !== demand.version) continue;
          throw error;
        }
        if (!valid()) {
          if (!demand.users) return;
          throw new RpcError('观察或分支已变化');
        }
        if (version !== demand.version) continue;
        if (detail.id !== itemId) throw new RpcError('详情响应类型错误');
        return details.put(branch, detail);
      }
    })().finally(() => {
      if (demand.pending?.result === pending) demand.pending = undefined;
    });
    demand.pending = { identity, scope, targetScope, result: pending };
    return pending;
  }
  timeline(
    observed: string,
    sessionId: string,
    turnId: string,
    position: ItemPosition,
    current: () => boolean = () => true,
  ) {
    return this.processRead('session/timeline', observed, sessionId, turnId, position, undefined, current);
  }
  groupItems(
    observed: string,
    sessionId: string,
    turnId: string,
    group: ItemGroup,
    position: ItemPosition,
    current: () => boolean = () => true,
  ) {
    return this.processRead('session/groupItems', observed, sessionId, turnId, position, group, current);
  }
  private processRead(
    method: 'session/timeline' | 'session/groupItems',
    observed: string,
    sessionId: string,
    turnId: string,
    position: ItemPosition,
    group: ItemGroup | undefined,
    current: () => boolean,
  ) {
    const branch = this.selectedBranch(sessionId);
    const identity = this.identity(observed);
    if (!branch || !identity) return Promise.reject(new RpcError('观察或分支不可用'));
    const scope = this.directory.existingContent(observed)?.sessionScope,
      targetScope = this.targetBranchScope(sessionId);
    const key = JSON.stringify([method, identity, observed, sessionId, branch, turnId, position, group]);
    const existing = this.processReads.get(key);
    if (existing && existing.scope === scope && existing.targetScope === targetScope) {
      existing.readers.add(current);
      return existing.promise;
    }
    const readers = new Set([current]);
    const valid = () =>
      this.identity(observed) === identity &&
      this.directory.existingContent(observed)?.sessionScope === scope &&
      this.targetBranchScope(sessionId) === targetScope &&
      this.selectedBranch(sessionId) === branch;
    const pending = (async () => {
      for (;;) {
        const version = this.processVersion(sessionId, turnId),
          stamp = this.processStamp(observed);
        let page: TimelinePage | ItemPage;
        try {
          if (method === 'session/timeline')
            page = await this.client.call<TimelinePage>(method, {
              observed_session_id: observed,
              session_id: sessionId,
              branch_id: branch,
              turn_id: turnId,
              position,
            } satisfies TimelineParams);
          else {
            if (!group) throw new RpcError('过程分组不可用');
            page = await this.client.call<ItemPage>(method, {
              observed_session_id: observed,
              session_id: sessionId,
              branch_id: branch,
              turn_id: turnId,
              group,
              position,
            } satisfies GroupItemsParams);
          }
        } catch (error) {
          if (!valid()) throw new RpcError('观察或分支已变化');
          if (version !== this.processVersion(sessionId, turnId)) continue;
          throw error;
        }
        if (!valid()) throw new RpcError('观察或分支已变化');
        if (![...readers].some((reader) => reader())) return page;
        if (version !== this.processVersion(sessionId, turnId)) continue;
        if (page.range.session_id !== sessionId || page.range.turn_id !== turnId)
          throw new RpcError('过程页面目标错误');
        if (method === 'session/timeline') this.timelinePage(observed, branch, page as TimelinePage, stamp);
        else this.groupPage(observed, branch, page as ItemPage, stamp);
        return page;
      }
    })();
    this.processReads.set(key, { scope, targetScope, readers, promise: pending });
    void pending
      .finally(() => {
        if (this.processReads.get(key)?.promise === pending) this.processReads.delete(key);
      })
      .catch(() => {});
    return pending;
  }
  async restore(group: 'all' | 'projects' | 'sessions' = 'all', sessionMissing?: (id: string) => void) {
    const generation = this.generation;
    const ordered = [...this.desired].sort(
      (a, b) => Number(a[1].scope.kind === 'session') - Number(b[1].scope.kind === 'session'),
    );
    for (const [key, observation] of ordered) {
      if (generation !== this.generation) return;
      if (
        (group !== 'all' && (group === 'sessions') !== (observation.scope.kind === 'session')) ||
        this.desired.get(key) !== observation
      )
        continue;
      try {
        await this.ensure(key, observation);
      } catch (error) {
        if (generation !== this.generation || this.desired.get(key) !== observation) continue;
        if (observation.scope.kind !== 'session') throw error;
        if (error instanceof RpcError && error.kind === 'NotFound') {
          this.retire(key, observation);
          sessionMissing?.(observation.scope.session_id);
        }
        // A failed session observation is retryable without restarting the shared connection.
      }
    }
    if (generation === this.generation && group !== 'projects')
      for (const lease of this.detailDemands.values())
        if (lease.users && this.identity(lease.observed)) await this.loadDetail(lease);
  }
  private invalidateProjectRead(projectId: string) {
    const read = this.projectReads.get(projectId);
    if (!read) return;
    read.invalidated = true;
    this.projectReads.delete(projectId);
  }
  private async readProject(projectId: string, current: () => boolean): Promise<Project> {
    for (;;) {
      let read = this.projectReads.get(projectId);
      if (!read) {
        const started: ProjectRead = {
          result: Promise.resolve(this.client.call<Project>('project/read', { project_id: projectId })),
        };
        this.projectReads.set(projectId, started);
        const release = () => {
          if (this.projectReads.get(projectId) === started) this.projectReads.delete(projectId);
        };
        void started.result.then(release, release);
        read = started;
      }
      try {
        const project = await read.result;
        if (!read.invalidated || !current()) return project;
      } catch (error) {
        if (!read.invalidated || !current()) throw error;
      }
    }
  }
  private invalidateMetadata(key: string, observation: Observation) {
    observation.version++;
    if (!observation.id || observation.metadata) return observation.metadata;
    const generation = this.generation;
    const valid = () =>
      generation === this.generation && this.desired.get(key) === observation && !!observation.id;
    const pending = (async () => {
      while (valid()) {
        const version = observation.version;
        const current = () => valid() && version === observation.version;
        const scope = observation.scope;
        let projects: Project[] = [],
          sessions: Session[] = [],
          branches: Branch[] = [];
        let missing: Session[] = [];
        const known =
          scope.kind === 'project'
            ? [...this.directory.sessions.values()].filter(
                (session) => session.project_id === scope.project_id && !session.parent_id,
              )
            : [];
        try {
          if (scope.kind === 'projects') projects = await this.client.call<Project[]>('project/list');
          else if (scope.kind === 'project') {
            const [project, rows] = await Promise.all([
              this.readProject(scope.project_id, current).catch((error) => {
                if (error instanceof RpcError && error.kind === 'NotFound') return undefined;
                throw error;
              }),
              this.client.call<Session[]>('project/sessions', { project_id: scope.project_id }),
            ]);
            projects = project ? [project] : [];
            sessions = rows;
            const present = new Set(rows.map((session) => session.id));
            missing = (
              await Promise.all(
                known
                  .filter((session) => !present.has(session.id))
                  .map(async (session) => {
                    try {
                      await this.client.call<Session>('session/read', { session_id: session.id });
                      return undefined;
                    } catch (error) {
                      if (error instanceof RpcError && error.kind === 'NotFound') return session;
                      throw error;
                    }
                  }),
              )
            ).filter((session): session is Session => !!session);
          } else {
            const session = await this.client.call<Session>('session/read', { session_id: scope.session_id });
            const paths = await this.client.call<Branch[]>('session/branches', {
              session_id: scope.session_id,
            });
            const verified = await this.client.call<Session>('session/read', {
              session_id: scope.session_id,
            });
            if (!current() || session.revision !== verified.revision) continue;
            sessions = [verified];
            branches = paths;
            try {
              projects = [await this.readProject(session.project_id, current)];
            } catch (error) {
              if (!(error instanceof RpcError) || error.kind !== 'NotFound') throw error;
            }
          }
        } catch (error) {
          if (!valid()) return;
          if (version !== observation.version) continue;
          throw error;
        }
        if (!valid()) return;
        if (version !== observation.version) continue;
        observation.projects = projects;
        this.metadata({ scope, projects, sessions, branches });
        for (const session of missing)
          if (this.directory.sessions.get(session.id) === session)
            this.change({ kind: 'session_deleted', session_id: session.id });
        return;
      }
    })();
    observation.metadata = pending;
    void pending
      .finally(() => {
        if (observation.metadata === pending) observation.metadata = undefined;
      })
      .catch(() => {});
    return pending;
  }
  private ensure(key: string, observation: Observation): Promise<void> {
    if (!this.client.connected || this.desired.get(key) !== observation) return Promise.resolve();
    if (observation.pending) return observation.pending;
    if (observation.failure) return Promise.reject(observation.failure);
    if (observation.id) return Promise.resolve();
    const generation = this.generation;
    const valid = () => generation === this.generation && this.desired.get(key) === observation;
    observation.failed = false;
    observation.pending = (async () => {
      const registering = this.client.subscribe(observation.scope, (event) => {
        if (!valid()) return;
        const scope = observation.scope;
        if (event.kind === 'project_changed') this.invalidateProjectRead(event.project_id);
        if (event.kind === 'projects_changed')
          for (const projectId of this.projectReads.keys()) this.invalidateProjectRead(projectId);
        if (
          event.kind === 'session_changed' &&
          (scope.kind === 'project' || (scope.kind === 'session' && event.session_id !== scope.session_id))
        ) {
          this.queueSessionRead(key, observation, event.session_id);
          return;
        }
        if (
          [
            'project_changed',
            'projects_changed',
            'session_changed',
            'branches_changed',
            'sessions_changed',
          ].includes(event.kind)
        ) {
          void this.invalidateMetadata(key, observation)?.catch((error) => {
            if (valid()) this.detailError(error);
          });
        } else {
          if (event.kind === 'session_deleted') observation.changedSessions.delete(event.session_id);
          this.change(event);
        }
      });
      observation.registered = true;
      if (observation.scope.kind === 'session' && observation.contentUsers) {
        observation.contentStarted = true;
        this.opened(observation.scope.session_id);
      }
      await registering;
      if (!valid()) return;
      observation.id = key;
      await this.invalidateMetadata(key, observation);
      if (!valid()) return;
      this.publish();
      if (observation.scope.kind === 'session') {
        if (observation.contentStarted) this.ready(observation.scope.session_id);
        void this.readMembers(observation);
      }
      const dirty = observation.changedSessions.values().next().value;
      if (dirty) this.queueSessionRead(key, observation, dirty);
    })()
      .catch((error: unknown) => {
        if (valid() && this.client.connected) {
          observation.failed = true;
          if (observation.registered) {
            observation.registered = false;
            void this.client.unsubscribe(observation.scope).catch(() => {});
          }
          observation.id = undefined;
          if (observation.scope.kind === 'session')
            observation.failure = error instanceof Error ? error : new Error(String(error));
        }
        throw error;
      })
      .finally(() => {
        if (!valid()) return;
        observation.pending = undefined;
        this.publish();
      });
    return observation.pending;
  }
}
export const subscriptions = new Subscriptions(rpc, facts);
