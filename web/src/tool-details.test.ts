import { describe, expect, it } from 'vite-plus/test';
import { ToolDetails } from './tool-details';
import type { RpcClient } from './rpc';
import type { ToolInputResponse, ToolResultResponse } from './protocol';
const identity = (part_id = 'p') => ({ session_id: 's', message_id: 'm', part_id });
class Client {
  connected = true;
  instanceId = 'one';
  requests: {
    method: string;
    id: ReturnType<typeof identity>;
    resolve: (value: ToolResultResponse | ToolInputResponse) => void;
  }[] = [];
  call(method: string, id: ReturnType<typeof identity>) {
    return new Promise<ToolResultResponse | ToolInputResponse>((resolve) =>
      this.requests.push({ method, id, resolve }),
    );
  }
}
const response = (
  part_id = 'p',
  durability: 'temporary' | 'confirmed' = 'temporary',
): ToolResultResponse => ({
  kind: 'available',
  part_id,
  durability,
  content: { kind: 'ok', text: 'full output', attachments: [] },
});
const settle = async () => {
  for (let i = 0; i < 6; i++) await Promise.resolve();
};
describe('shared tool results', () => {
  it('deduplicates panes and promotes an in-flight temporary result without fetching twice', async () => {
    const client = new Client(),
      cache = new ToolDetails(client as unknown as RpcClient);
    cache.validate('p');
    const first = cache.retainResult(identity()),
      second = cache.retainResult(identity());
    expect(client.requests).toHaveLength(1);
    cache.confirm('p');
    client.requests[0].resolve(response());
    await settle();
    expect(first.state()).toMatchObject({ kind: 'loaded', durability: 'confirmed' });
    expect(second.state()).toBe(first.state());
    first.release();
    second.release();
    const reopened = cache.retainResult(identity());
    expect(reopened.state().kind).toBe('loaded');
    expect(client.requests).toHaveLength(1);
    reopened.release();
  });
  it('shares limits and invalidation across input and output while keeping their content separate', async () => {
    const client = new Client(),
      cache = new ToolDetails(client as unknown as RpcClient);
    for (const id of ['a', 'b', 'c']) cache.validate(id);
    const a = cache.retainResult(identity('a')),
      input = cache.retainInput(identity('a')),
      b = cache.retainResult(identity('b')),
      c = cache.retainInput(identity('c'));
    const queued = cache.retainInput(identity('b'));
    expect(client.requests).toHaveLength(4);
    expect(client.requests.map((request) => request.method)).toEqual([
      'session/toolResult',
      'session/toolInput',
      'session/toolResult',
      'session/toolInput',
    ]);
    cache.invalidate('a');
    for (const request of client.requests.slice(0, 2)) request.resolve(response('a'));
    await settle();
    expect(a.state().kind).toBe('failed');
    expect(input.state().kind).toBe('failed');
    expect(client.requests).toHaveLength(5);
    for (const lease of [a, input, b, c, queued]) lease.release();
    for (const request of client.requests.slice(2)) request.resolve(response(request.id.part_id));
    await settle();
  });
  it('applies one byte budget to parameters and output and retries after releasing demand', async () => {
    const client = new Client(),
      cache = new ToolDetails(client as unknown as RpcClient, 2000);
    cache.validate('p');
    const result = cache.retainResult(identity()),
      input = cache.retainInput(identity());
    const output = response();
    if (output.kind === 'available' && output.content.kind === 'ok') output.content.text = 'x'.repeat(500);
    const argumentsResponse: ToolInputResponse = {
      kind: 'available',
      part_id: 'p',
      durability: 'confirmed',
      content: { command: 'y'.repeat(500) },
    };
    client.requests[0].resolve(output);
    await settle();
    client.requests[1].resolve(argumentsResponse);
    await settle();
    expect(result.state().kind).toBe('loaded');
    expect(input.state().kind).toBe('failed');
    result.release();
    input.retry();
    expect(client.requests).toHaveLength(3);
    client.requests[2].resolve(argumentsResponse);
    await settle();
    expect(input.state()).toMatchObject({ kind: 'loaded', content: { command: 'y'.repeat(500) } });
    input.release();
  });
  it('does not revive a revoked result when its old request completes', async () => {
    const client = new Client(),
      cache = new ToolDetails(client as unknown as RpcClient);
    cache.validate('p');
    const lease = cache.retainResult(identity());
    cache.invalidate('p');
    client.requests[0].resolve(response());
    await settle();
    expect(lease.state().kind).toBe('failed');
    lease.release();
  });
  it('reuses confirmed content only after a baseline validates it and separates host instances', async () => {
    const client = new Client(),
      cache = new ToolDetails(client as unknown as RpcClient);
    cache.validate('p');
    let lease = cache.retainResult(identity());
    client.requests[0].resolve(response('p', 'confirmed'));
    await settle();
    lease.release();
    cache.reset();
    lease = cache.retainResult(identity());
    expect(lease.state().kind).toBe('idle');
    expect(client.requests).toHaveLength(1);
    cache.validate('p');
    expect(lease.state().kind).toBe('loaded');
    lease.release();
    client.instanceId = 'two';
    cache.reset(true);
    cache.validate('p');
    lease = cache.retainResult(identity());
    expect(client.requests).toHaveLength(2);
    lease.release();
    client.requests[1].resolve(response());
    await settle();
  });
  it('bounds concurrent reads and leaves undemanded results unread', async () => {
    const client = new Client(),
      cache = new ToolDetails(client as unknown as RpcClient);
    const leases = Array.from({ length: 9 }, (_, i) => {
      const id = String(i);
      cache.validate(id);
      return cache.retainResult(identity(id));
    });
    expect(client.requests).toHaveLength(4);
    leases[8].release();
    client.requests[0].resolve(response('0'));
    await settle();
    expect(client.requests).toHaveLength(5);
    for (const lease of leases) lease.release();
    for (const request of client.requests.slice(1)) request.resolve(response(request.id.part_id));
    await settle();
    expect(client.requests).toHaveLength(5);
  });
});
