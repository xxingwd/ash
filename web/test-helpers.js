export async function waitForApp(page) {
  await page.waitForFunction(() => document.querySelector('.app-shell').getAttribute('aria-busy') === 'false');
}

export async function openSettings(page, section = '外观') {
  if (await page.locator('#show-settings').isVisible()) await page.locator('#show-settings').click();
  else await page.keyboard.press('Control+,');
  await page.getByRole('tab', { name: section, exact: true }).click();
}

export async function setTheme(page, value) {
  await openSettings(page);
  await page.getByLabel('配色', { exact: true }).selectOption(value);
  await page.locator('#close-settings').click();
  await page.locator('#settings-dialog').waitFor({ state: 'hidden' });
}

// Render real Solid message components against a deterministic wire baseline.
// Only API traffic is mocked; scripts, fonts, icons and highlighting come from ash-web.
export async function mockConversation(page, text, { directory = '/fixture/render', id = 'render-session', tools = [], thought, summary = null } = {}) {
  const view = { id, title: '渲染检查', phase: 'idle', queued_turns: 0, last_result: 'stopped', current_input: null,
    stats: { turns: 1, completed_tool_calls: 0, usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 } },
    context: null, activity: null, collaboration: null };
  await page.addInitScript(({ directory, id }) => {
    if (window.top !== window) return;
    localStorage.setItem('ash.web-projects', JSON.stringify([{ directory, name: 'Render fixture' }]));
    localStorage.setItem('ash.last-session', JSON.stringify({ directory, id }));
  }, { directory, id });
  await page.route('**/api/**', route => {
    const url = new URL(route.request().url());
    if (url.pathname.startsWith('/api/workspace/')) return route.continue();
    if (url.pathname === '/api/settings/models') return route.fulfill({ json: {} });
    if (url.pathname === '/api/settings/extensions') return route.fulfill({ json: { mcp_servers: [], disabled_skills: [] } });
    if (url.pathname === '/api/settings/skills') return route.fulfill({ json: [] });
    if (url.pathname === '/api/projects') return route.fulfill({ json: [{ directory, name: 'Render fixture', sessions: [{ session_id: id, title: view.title }], active_sessions: [] }] });
    if (url.pathname.endsWith('/events')) {
      const baseline = { view, summary, active: null, turns: [{ id: 'render-turn', input: { source: 'user', input: { content: [{ Text: '检查渲染效果' }] } }, steps: [{ items: [...(thought ? [{ Thought: { text: thought, elapsed_seconds: 1 } }] : []), { Text: text }, ...tools.map(tool => ({ ToolCall: tool }))] }], result: { Stopped: 'EndTurn' } }] };
      return route.fulfill({ contentType: 'text/event-stream', body: `event: baseline\ndata: ${JSON.stringify(baseline)}\n\n` });
    }
    return route.fulfill({ json: view });
  });
  return async next => { text = next; await page.reload(); await waitForApp(page); await page.locator('.markdown:visible').first().waitFor(); };
}
