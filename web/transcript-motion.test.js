import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import {
  makeMessage,
  textPart,
  toolPart,
  toolPreview,
  zeroUsage,
  mockConversation,
  waitForApp,
} from './test-helpers.js';

const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  configFile: fileURLToPath(new URL('./vite.config.ts', import.meta.url)),
  server: { host: '127.0.0.1', port: 0, open: false },
});
const frames = (page) =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const finishAnimations = (transcript) =>
  transcript.evaluate((node) => {
    for (const animation of node.getAnimations({ subtree: true })) {
      if (animation.effect.getComputedTiming().iterations !== Infinity) animation.finish();
    }
  });
async function checkResize(page, transcript, reduced) {
  await frames(page);
  const motion = await transcript.evaluate((node) => {
    const animation = node
      .getAnimations()
      .find((item) => item.effect.getKeyframes().some((frame) => 'height' in frame));
    if (!animation) return null;
    animation.pause();
    const keyframes = animation.effect.getKeyframes();
    const start = parseFloat(keyframes[0].height);
    const end = parseFloat(keyframes.at(-1).height);
    animation.currentTime = Number(animation.effect.getTiming().duration) / 2;
    return { start, end, middle: node.getBoundingClientRect().height };
  });
  if (reduced) assert.equal(motion, null, 'Reduced motion installs the final layout immediately');
  else {
    assert.ok(motion, 'Explicit toggles animate the transcript height');
    assert.ok(motion.middle > Math.min(motion.start, motion.end));
    assert.ok(motion.middle < Math.max(motion.start, motion.end));
  }
}
async function expectAutomaticLayout(transcript, label) {
  const finite = await transcript.evaluate((node) =>
    [node, ...node.querySelectorAll('.conversation-step, .step-content')]
      .flatMap((target) => target.getAnimations())
      .filter((animation) => animation.effect.getComputedTiming().iterations !== Infinity)
      .map((animation) => animation.effect.getKeyframes()),
  );
  assert.deepEqual(finite, [], `${label}: automatic layout and classification have no motion`);
  assert.equal(await transcript.getAttribute('data-motion'), null);
}

let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  for (const width of [1440, 375])
    for (const colorScheme of ['light', 'dark'])
      for (const reduced of [false, true]) {
        const page = await browser.newPage({
          viewport: { width, height: 960 },
          colorScheme,
          reducedMotion: reduced ? 'reduce' : 'no-preference',
        });
        const errors = [];
        page.on('pageerror', (error) => errors.push(error.message));
        try {
          const fixture = await mockConversation(page, 'Earlier answer');
          await page.goto(server.resolvedUrls.local[0]);
          await waitForApp(page);
          // Long test-only timing makes intermediate frames observable; animations are finished explicitly.
          await page.evaluate(() => document.documentElement.style.setProperty('--motion-normal', '2s'));
          const thought = {
            id: 'motion-thought',
            body: {
              kind: 'reasoning',
              text: 'Working through the problem',
              elapsed_seconds: 1,
              finished: false,
            },
          };
          const message = makeMessage('motion-process', 'render-session', [thought], {
            parent_id: 'output-entry',
            execution: { kind: 'running', started_at: new Date().toISOString(), usage: zeroUsage },
          });
          fixture.emit(message);
          const entry = page.locator('#message-motion-process');
          const transcript = entry.locator('.transcript');
          const thoughtPart = entry.locator('[data-part="motion-thought"]');
          await thoughtPart.waitFor();
          const originalThought = await thoughtPart.elementHandle();
          const originalThoughtStep = await thoughtPart.evaluateHandle((node) =>
            node.closest('.conversation-step'),
          );
          assert.equal(await entry.locator('.transcript-current').count(), 0);
          assert.equal(
            await thoughtPart.evaluate(
              (node) =>
                node.closest('.conversation-step').hasAttribute('data-retained') &&
                !node.closest('.conversation-step').hasAttribute('data-process') &&
                node.closest('.conversation-step').parentElement ===
                  document.querySelector('#message-motion-process .process-window'),
            ),
            true,
          );
          await expectAutomaticLayout(transcript, 'Initial mount');
          thought.body.finished = true;
          message.parts.push(
            textPart('motion-text', 'A response with **stable content**.\n\nSecond paragraph.'),
          );
          fixture.emit(message);
          const text = entry.locator('[data-part="motion-text"]');
          await text.waitFor();
          await expectAutomaticLayout(transcript, 'Completing a thought and adding current Text');
          assert.ok(
            await originalThought.evaluate(
              (node, { step, parent }) =>
                node.isConnected &&
                node.closest('.conversation-step') === step &&
                step.hasAttribute('data-process') &&
                step.parentElement === parent,
              {
                step: originalThoughtStep,
                parent: await entry.locator('.process-window').elementHandle(),
              },
            ),
            'Classification keeps the original Step in the one timeline',
          );
          await finishAnimations(transcript);

          const status = entry.locator('.message-status');
          await status.click();
          assert.equal(await status.getAttribute('aria-expanded'), 'false');
          await checkResize(page, transcript, reduced);
          await finishAnimations(transcript);
          await status.click();
          assert.equal(await status.getAttribute('aria-expanded'), 'true');
          await checkResize(page, transcript, reduced);
          await finishAnimations(transcript);
          await status.click();
          assert.equal(await status.getAttribute('aria-expanded'), 'false');
          await checkResize(page, transcript, reduced);
          await finishAnimations(transcript);
          await status.click();
          assert.equal(await status.getAttribute('aria-expanded'), 'true');
          await checkResize(page, transcript, reduced);
          await finishAnimations(transcript);
          assert.ok(await status.evaluate((node) => node === document.activeElement));

          const paragraph = await text.locator('p').first().elementHandle();
          const textParent = await text.evaluateHandle(
            (node) => node.closest('.conversation-step').parentElement,
          );
          const tool = toolPart({
            id: 'motion-tool',
            name: 'bash',
            input: { command: 'pwd' },
            preview: toolPreview('pwd'),
          });
          message.parts.push(tool);
          fixture.emit(message);
          await entry.locator('[data-part="motion-tool"]').waitFor();
          assert.ok(
            await paragraph.evaluate((node) => node.isConnected && !!node.closest('.process-window')),
          );
          assert.ok(
            await text.evaluate(
              (node, parent) =>
                node.closest('.conversation-step').parentElement === parent &&
                node.closest('.conversation-step').hasAttribute('data-process'),
              textParent,
            ),
            'Completing Text changes only its classification, never its parent',
          );
          await expectAutomaticLayout(transcript, 'Completing Text and starting a tool');
          await finishAnimations(transcript);

          await paragraph.evaluate((node) => {
            window.getSelection().selectAllChildren(node);
            window.savedMotionSelection = window.getSelection().toString();
          });
          message.parts.push(textPart('motion-final', 'Final answer'));
          fixture.emit(message);
          await entry.locator('[data-part="motion-final"]').waitFor();
          await expectAutomaticLayout(transcript, 'Adding current Text while a selection is active');
          assert.ok(await paragraph.evaluate((node) => node.isConnected));
          assert.ok(
            await page.evaluate(() => window.getSelection().toString() === window.savedMotionSelection),
          );
          await page.evaluate(() => window.getSelection().removeAllRanges());

          // A rapid reversal and a reader gesture cancel owned effects without leaving a fixed height or clipping flag.
          await status.click();
          await status.click();
          await transcript.evaluate((node) =>
            node.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: 1 })),
          );
          assert.equal(await transcript.evaluate((node) => node.getAnimations().length), 0);
          assert.equal(await transcript.getAttribute('data-motion'), null);
          assert.equal(await status.getAttribute('aria-expanded'), 'true');

          const completion = makeMessage(
            'motion-completion',
            'render-session',
            [
              {
                id: 'completion-thought',
                body: { kind: 'reasoning', text: 'Completed process', elapsed_seconds: 1, finished: true },
              },
              textPart('completion-text', Array(30).fill('Long retained completion text.').join('\n\n')),
            ],
            {
              parent_id: message.id,
              execution: { kind: 'running', started_at: new Date().toISOString(), usage: zeroUsage },
            },
          );
          fixture.emit(completion);
          const completionEntry = page.locator('#message-motion-completion');
          const completionTranscript = completionEntry.locator('.transcript');
          const completionStatus = completionEntry.locator('.message-status');
          const completionText = completionEntry.locator('[data-part="completion-text"]');
          await completionText.waitFor();
          assert.equal(
            await completionStatus.getAttribute('aria-expanded'),
            'true',
            'A long current Text no longer exhausts an automatic budget',
          );
          await expectAutomaticLayout(completionTranscript, 'Long current Text arrives automatically');
          const completionBefore = await completionTranscript.evaluate(
            (node) => node.getBoundingClientRect().height,
          );
          await completionStatus.click();
          assert.equal(await completionStatus.getAttribute('aria-expanded'), 'false');
          const completionAfter = await completionTranscript.evaluate(
            (node) => node.getBoundingClientRect().height,
          );
          assert.ok(
            Math.abs(completionAfter - completionBefore) <= 1,
            'A retained span taller than H keeps the same height on folding',
          );
          await expectAutomaticLayout(completionTranscript, 'Equal-height explicit fold needs no animation');
          await finishAnimations(completionTranscript);
          const completionNode = await completionText.elementHandle();
          const completionParent = await completionText.evaluateHandle((node) => node.parentElement);
          const completionStepParent = await completionText.evaluateHandle(
            (node) => node.closest('.conversation-step').parentElement,
          );
          const completionHeight = await completionNode.evaluate(
            (node) => node.getBoundingClientRect().height,
          );
          completion.execution = {
            ...completion.execution,
            kind: 'finished',
            finished_at: new Date().toISOString(),
            result: { kind: 'stopped', reason: 'end_turn' },
          };
          fixture.emit(completion);
          await completionEntry.locator('.message-result').getByText('Worked', { exact: true }).waitFor();
          assert.equal(await completionStatus.getAttribute('aria-expanded'), 'false');
          assert.ok(
            await completionNode.evaluate(
              (node, { parent, stepParent, height }) => {
                return (
                  node.isConnected &&
                  node.parentElement === parent &&
                  node.closest('.conversation-step').parentElement === stepParent &&
                  Math.abs(node.getBoundingClientRect().height - height) <= 1
                );
              },
              { parent: completionParent, stepParent: completionStepParent, height: completionHeight },
            ),
            'Completion keeps the tail node, parent and height',
          );
          await expectAutomaticLayout(completionTranscript, 'Execution completion folds only the prefix');

          // A real explicit resize remains the same animation while streamed content changes its endpoint.
          const retargetPrefix = textPart('retarget-prefix', 'Short process text');
          const retarget = makeMessage(
            'motion-retarget',
            'render-session',
            [retargetPrefix, textPart('retarget-tail', 'Stable retained tail')],
            {
              parent_id: completion.id,
              execution: { kind: 'running', started_at: new Date().toISOString(), usage: zeroUsage },
            },
          );
          fixture.emit(retarget);
          const retargetEntry = page.locator('#message-motion-retarget');
          const retargetTranscript = retargetEntry.locator('.transcript');
          const retargetStatus = retargetEntry.locator('.message-status');
          await retargetEntry.locator('[data-part="retarget-prefix"]').waitFor();
          await retargetStatus.click();
          await finishAnimations(retargetTranscript);
          await retargetStatus.click();
          assert.equal(await retargetStatus.getAttribute('aria-expanded'), 'true');
          if (reduced) await expectAutomaticLayout(retargetTranscript, 'Reduced-motion explicit expansion');
          else
            assert.ok(
              await retargetTranscript.evaluate((node) => {
                const animation = node
                  .getAnimations()
                  .find((item) => item.effect.getKeyframes().some((frame) => 'height' in frame));
                if (!animation) return false;
                window.transcriptRetarget = {
                  animation,
                  target: parseFloat(animation.effect.getKeyframes().at(-1).height),
                };
                return animation.playState === 'running';
              }),
              'The explicit short-prefix expansion must start a real height animation',
            );
          retargetPrefix.body.text = Array(30).fill('A streamed longer process paragraph.').join('\n\n');
          fixture.emit(retarget);
          await retargetEntry.locator('[data-part="retarget-prefix"] p').nth(29).waitFor();
          if (reduced) await expectAutomaticLayout(retargetTranscript, 'Reduced-motion process growth');
          else
            await page.waitForFunction(() => {
              const node = document.querySelector('#message-motion-retarget .transcript');
              const saved = window.transcriptRetarget;
              if (!node || !saved || !node.getAnimations().includes(saved.animation)) return false;
              const children = [...node.children].filter((child) => !child.hidden);
              const natural =
                children.at(-1).getBoundingClientRect().bottom - children[0].getBoundingClientRect().top;
              const target = parseFloat(saved.animation.effect.getKeyframes().at(-1).height);
              return target > saved.target + 20 && Math.abs(target - natural) <= 1;
            });
          await finishAnimations(retargetTranscript);

          const late = makeMessage(
            'motion-late',
            'render-session',
            [
              textPart('motion-long-process', Array(30).fill('A long process line.').join('\n\n')),
              textPart('motion-late-final', 'Short final answer'),
            ],
            { parent_id: retarget.id },
          );
          fixture.emit(late);
          const lateEntry = page.locator('#message-motion-late');
          const lateTranscript = lateEntry.locator('.transcript');
          const lateStatus = lateEntry.locator('.message-status');
          await lateStatus.waitFor();
          await page.evaluate(async () => {
            const { readingFor } = await import('/src/pane-state.ts');
            readingFor('primary', 'render-project/render-session').following = true;
            const host = document.querySelector('#conversation');
            host.scrollTop = host.scrollHeight;
          });
          await lateStatus.click();
          await lateEntry.locator('[data-part="motion-long-process"]').waitFor();
          await frames(page);
          await expectAutomaticLayout(
            lateTranscript,
            'A first historical process page arrives automatically',
          );
          assert.ok(
            await lateTranscript
              .locator('.process-window')
              .evaluate(
                (node) =>
                  node.scrollHeight > node.clientHeight &&
                  Math.abs(
                    node.clientHeight -
                      Math.min(18 * parseFloat(getComputedStyle(node).lineHeight), innerHeight * 0.54),
                  ) <= 2,
              ),
            'The late page installs its final capped viewport without creating an automatic animation',
          );
          assert.equal(
            await page.evaluate(async () => {
              const { readingFor } = await import('/src/pane-state.ts');
              return readingFor('primary', 'render-project/render-session').following;
            }),
            false,
            'Opening pauses tail-follow before any animation finishes',
          );
          await lateTranscript.evaluate((node) =>
            node.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true })),
          );
          assert.equal(await lateTranscript.getAttribute('data-motion'), null);
          assert.deepEqual(errors, []);
        } finally {
          await page.close();
        }
      }
  console.log(
    'Transcript motion passes: only explicit toggle height animations, motion-free classification and completion, stable parents, selection, reversal, gestures and reduced motion in both themes and sizes.',
  );
} finally {
  await browser?.close();
  await server.close();
}
