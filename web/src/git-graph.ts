import type { GitCommit } from './workspace-api';

export const COMMIT_ROW_HEIGHT = 38;
export const TOUCH_COMMIT_ROW_HEIGHT = 44;
export const LANE_WIDTH = 12;
const MAX_LANES = 12;
const PALETTE = 6;

export type CommitRow = {
  commit: GitCommit;
  /** Lane occupied by this commit. */
  lane: number;
  /** Lanes entering from above; null means the lane is empty. */
  before: (string | null)[];
  /** Lanes leaving below; null means the lane is empty. */
  after: (string | null)[];
  /** Lane index of each parent edge. */
  parents: number[];
};

export type CommitGraph = {
  rows: CommitRow[];
  lanes: number;
};

/**
 * Assign commits to lanes in topological order. A lane holds the next commit
 * expected in that column, so merges and branches stay stable across rows.
 */
export function commitGraph(commits: readonly GitCommit[]): CommitGraph {
  const lanes: (string | null)[] = [];
  const rows: CommitRow[] = [];
  let width = 1;
  for (const commit of commits) {
    let lane = lanes.indexOf(commit.hash);
    const before = lanes.slice();
    if (lane < 0) {
      lane = lanes.indexOf(null);
      if (lane < 0) {
        lane = lanes.length;
        lanes.push(null);
      }
      lanes[lane] = commit.hash;
    }
    lanes[lane] = null;
    const parents: number[] = [];
    for (const [index, parent] of commit.parents.entries()) {
      let target = lanes.indexOf(parent);
      if (target < 0) {
        target = index === 0 && lanes[lane] === null ? lane : lanes.indexOf(null);
        if (target < 0) {
          target = lanes.length;
          lanes.push(parent);
        } else lanes[target] = parent;
      }
      parents.push(target);
    }
    const after = lanes.slice();
    width = Math.max(width, before.length, after.length);
    rows.push({ commit, lane, before, after, parents });
  }
  return {
    rows: rows.map((row) => ({
      ...row,
      before: pad(row.before, width),
      after: pad(row.after, width),
    })),
    lanes: width,
  };
}

function pad(lanes: readonly (string | null)[], width: number) {
  return Array.from({ length: width }, (_, index) => lanes[index] ?? null);
}

/** The graph column shrinks when a repository has many concurrent lanes. */
export function graphWidth(lanes: number) {
  return 8 + Math.max(1, Math.min(lanes, MAX_LANES)) * LANE_WIDTH;
}

export function laneX(lane: number, lanes: number) {
  const count = Math.max(1, lanes);
  return 4 + ((lane + 0.5) * (graphWidth(lanes) - 8)) / count;
}

export function laneColor(lane: number) {
  return `var(--git-lane-${(lane % PALETTE) + 1})`;
}
