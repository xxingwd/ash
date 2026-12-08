import { createDelayedLoading } from '../delayed-loading';
import * as Dialog from '@kobalte/core/dialog';
import { Button } from '@kobalte/core/button';
import { TextField } from '@kobalte/core/text-field';
import { createEffect, createSignal, For, on, onCleanup, onMount, Show, type JSX } from 'solid-js';
import { errorDetails } from '../api';
import {
  accountIdentifier,
  accountKey,
  removeBotAccount,
  saveBotAccount,
  loadBotAccounts,
  type AccountTransport,
  type BotAccount,
} from '../bots-api';
import { WeixinLoginSetup } from './bot-channel-setup';
import { FormField } from './form-field';
import { Icon } from './icon';
import { ScrollArea } from './scroll-area';
import { SelectField } from './select-field';
import styles from './bot-settings.module.css';

function BotSettingsDialog(props: {
  title: string;
  description: string;
  busy: boolean;
  onClose: () => void;
  returnFocus: HTMLElement;
  children: JSX.Element;
  actions: JSX.Element;
}) {
  let body!: HTMLDivElement;
  createEffect(
    on(
      () => props.title,
      () => body.focus(),
      { defer: true },
    ),
  );
  return (
    <Dialog.Root
      open
      onOpenChange={(open) => !open && !props.busy && props.onClose()}
      translations={{ dismiss: '关闭' }}
    >
      <Dialog.Portal>
        <Dialog.Overlay class="dialog-overlay" />
        <Dialog.Content
          class="dialog-content"
          data-layout="form"
          onCloseAutoFocus={(event) => {
            event.preventDefault();
            if (props.returnFocus.checkVisibility()) props.returnFocus.focus({ preventScroll: true });
          }}
        >
          <div class="dialog-title-row">
            <Dialog.Title>{props.title}</Dialog.Title>
            <Dialog.CloseButton class="icon-button" aria-label={`关闭${props.title}`} disabled={props.busy}>
              <Icon name="close" />
            </Dialog.CloseButton>
          </div>
          <ScrollArea ref={body} class={styles.body} tabIndex={0} aria-label={props.title}>
            <Dialog.Description class={styles.help}>{props.description}</Dialog.Description>
            {props.children}
          </ScrollArea>
          <div class="dialog-actions">{props.actions}</div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

const platforms = { feishu: '飞书', qq: 'QQ', weixin: '微信' };
const channelAccess = '渠道仅支持私聊。任何能在平台上私聊该账号的人都能使用此 Bot。请使用专用账号。';

export function BotAccounts(props: { botId: string }) {
  const [opener, setOpener] = createSignal<HTMLElement>();
  const [kind, setKind] = createSignal<AccountTransport['kind']>('feishu');
  const [account, setAccount] = createSignal('');
  const [credential, setCredential] = createSignal('');
  const [editing, setEditing] = createSignal<BotAccount>();
  const [qrMode, setQrMode] = createSignal(false);
  const [accounts, setAccounts] = createSignal<BotAccount[]>();
  const [busy, setBusy] = createSignal(false);
  const visibleLoading = createDelayedLoading(() => busy() && !accounts());
  const [error, setError] = createSignal('');
  const [message, setMessage] = createSignal('');
  const lifetime = new AbortController();
  onCleanup(() => lifetime.abort());

  async function request(run: () => Promise<void>) {
    if (busy()) return;
    setBusy(true);
    setError('');
    setMessage('');
    try {
      await run();
    } catch (cause) {
      if (!lifetime.signal.aborted) setError(errorDetails(cause).message);
    } finally {
      if (!lifetime.signal.aborted) setBusy(false);
    }
  }

  const load = () =>
    request(async () => {
      const result = await loadBotAccounts(props.botId, lifetime.signal);
      lifetime.signal.throwIfAborted();
      setAccounts(result.accounts);
    });
  onMount(() => void load());

  const transport = (): AccountTransport => {
    const id = account().trim();
    const platform = kind();
    return platform === 'weixin' ? { kind: platform, bot_id: id } : { kind: platform, app_id: id };
  };
  const alreadyEnabled = () =>
    !editing() && accounts()?.some((entry) => accountKey(entry.transport) === accountKey(transport()));
  const canSave = () => !!accounts() && !busy() && !!account().trim() && !alreadyEnabled();

  function edit(entry?: BotAccount) {
    setEditing(entry);
    if (entry) setKind(entry.transport.kind);
    setAccount(entry ? accountIdentifier(entry.transport) : '');
    setCredential('');
    setError('');
    setMessage('');
  }

  function openForm(target: HTMLElement, entry?: BotAccount) {
    edit(entry);
    if (!entry) setKind('feishu');
    setOpener(target);
  }

  function closeForm() {
    edit();
    setOpener(undefined);
    setQrMode(false);
  }

  function upsertAccount(saved: BotAccount) {
    const key = accountKey(saved.transport);
    setAccounts((entries) =>
      entries!.some((entry) => accountKey(entry.transport) === key)
        ? entries!.map((entry) => (accountKey(entry.transport) === key ? saved : entry))
        : [...entries!, saved],
    );
  }

  function finishWeixinLogin(entry?: BotAccount) {
    closeForm();
    if (entry) {
      upsertAccount(entry);
      setMessage('微信账号已登录。');
    } else {
      void load();
    }
  }

  function save(event: SubmitEvent) {
    event.preventDefault();
    if (!canSave()) return;
    void request(async () => {
      const current = editing();
      const secret = credential();
      const target = current?.transport ?? transport();
      const saved = await saveBotAccount(
        props.botId,
        {
          transport: target,
          ...(secret.trim() ? { credential: secret } : {}),
        },
        lifetime.signal,
      );
      lifetime.signal.throwIfAborted();
      upsertAccount(saved);
      closeForm();
      setMessage(current ? '频道账号已更新。' : '频道账号已添加。');
    });
  }

  function remove(key: string) {
    void request(async () => {
      await removeBotAccount(props.botId, key, lifetime.signal);
      lifetime.signal.throwIfAborted();
      setAccounts((current) => current!.filter((entry) => accountKey(entry.transport) !== key));
      setMessage('已移除频道账号。消息收发已停止，已有会话历史仍可查看。');
    });
  }

  return (
    <>
      <section class={styles.section} aria-label="渠道配置">
        <div class={styles.sectionHeading}>
          <h2>渠道配置</h2>
          <Button
            class="secondary-button"
            disabled={!accounts() || busy()}
            onClick={(event) => openForm(event.currentTarget)}
          >
            添加渠道
          </Button>
        </div>
        <p class={styles.help}>{channelAccess}</p>
        <Show
          when={accounts()}
          fallback={
            <Show when={visibleLoading()}>
              <p class={styles.help} role="status">
                正在读取频道账号…
              </p>
            </Show>
          }
        >
          {(entries) => (
            <ul class={styles.accounts} aria-label="已配置的频道账号">
              <For each={entries().map((entry) => accountKey(entry.transport))}>
                {(key) => {
                  const entry = () => entries().find((item) => accountKey(item.transport) === key)!;
                  const title = () =>
                    `${platforms[entry().transport.kind]} · ${accountIdentifier(entry().transport)}`;
                  return (
                    <li class={styles.account}>
                      <div class={styles.accountDetails}>
                        <strong>{title()}</strong>
                        <span class={styles.help}>
                          {entry().credential_saved ? '凭据已保存' : '未保存凭据'}
                        </span>
                      </div>
                      <div class={styles.accountActions}>
                        <Button
                          class="secondary-button"
                          disabled={busy()}
                          aria-label={`编辑 ${title()}`}
                          onClick={(event) => openForm(event.currentTarget, entry())}
                        >
                          编辑
                        </Button>
                        <Button
                          class="secondary-button danger-text"
                          disabled={busy()}
                          aria-label={`移除 ${title()}`}
                          onClick={() => remove(key)}
                        >
                          移除
                        </Button>
                      </div>
                    </li>
                  );
                }}
              </For>
            </ul>
          )}
        </Show>
        <Show when={accounts()?.length === 0}>
          <p class={styles.help}>还没有配置频道账号。</p>
        </Show>
        <Show when={!opener() && error()}>
          <p class="form-error" role="alert">
            {error()}{' '}
            <Show when={!accounts()}>
              <Button class="text-button" disabled={busy()} onClick={() => void load()}>
                重试读取
              </Button>
            </Show>
          </p>
        </Show>
        <Show when={message()}>
          <p class={styles.help} role="status">
            {message()}
          </p>
        </Show>
      </section>
      <Show when={opener()} keyed>
        {(target) => (
          <BotSettingsDialog
            title={qrMode() ? '微信扫码登录' : editing() ? '编辑渠道' : '添加渠道'}
            description={qrMode() ? `使用微信扫描官方登录二维码。${channelAccess}` : channelAccess}
            busy={busy()}
            returnFocus={target}
            onClose={closeForm}
            actions={
              <>
                <Button class="secondary-button" disabled={busy()} onClick={closeForm}>
                  取消
                </Button>
                <Show when={qrMode()}>
                  <Button class="secondary-button" onClick={() => setQrMode(false)}>
                    返回手动配置
                  </Button>
                </Show>
                <Show when={!qrMode()}>
                  <Button type="submit" form="bot-accounts-form" class="primary-button" disabled={!canSave()}>
                    {editing() ? '保存账号' : '添加渠道'}
                  </Button>
                </Show>
              </>
            }
          >
            <Show when={qrMode()}>
              <WeixinLoginSetup botId={props.botId} onConfirmed={finishWeixinLogin} />
            </Show>
            <Show when={!qrMode()}>
              <form id="bot-accounts-form" class={styles.fields} onSubmit={save}>
                <SelectField
                  label="平台"
                  fieldLabel="平台"
                  value={kind()}
                  options={Object.entries(platforms).map(([value, label]) => ({ value, label }))}
                  disabled={busy() || !!editing()}
                  onChange={(value) => {
                    setKind(value as AccountTransport['kind']);
                    setAccount('');
                    setCredential('');
                  }}
                />
                <Show when={kind() === 'weixin' && !editing()}>
                  <div class={styles.setupActions}>
                    <Button
                      type="button"
                      class="secondary-button"
                      disabled={busy()}
                      onClick={() => setQrMode(true)}
                    >
                      微信扫码登录
                    </Button>
                    <span class={styles.help}>也可以在下方手动配置。</span>
                  </div>
                </Show>
                <FormField
                  label={kind() === 'weixin' ? '微信 Bot ID' : `${platforms[kind()]} App ID`}
                  value={account()}
                  disabled={busy()}
                  onChange={setAccount}
                  readOnly={!!editing()}
                >
                  <TextField.Input autocomplete="off" required />
                </FormField>
                <FormField
                  label={kind() === 'weixin' ? '微信 Bot Token' : `${platforms[kind()]} App Secret`}
                  description="已有保存的账号凭据可留空；凭据不会显示或回填。"
                  value={credential()}
                  disabled={busy()}
                  onChange={setCredential}
                >
                  <TextField.Input type="password" autocomplete="new-password" />
                </FormField>
                <Show when={alreadyEnabled()}>
                  <p class={styles.help}>该账号已配置，请在列表中选择编辑。</p>
                </Show>
              </form>
            </Show>
            <Show when={error()}>
              <p class="form-error" role="alert">
                {error()}
              </p>
            </Show>
          </BotSettingsDialog>
        )}
      </Show>
    </>
  );
}
