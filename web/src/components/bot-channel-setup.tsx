import { createSignal, onCleanup, onMount, Show } from 'solid-js';
import { errorDetails } from '../api';
import { cancelWeixinLogin, loadWeixinLogin, startWeixinLogin, type BotAccount } from '../bots-api';
import styles from './bot-channel-setup.module.css';

const requestTimeout = 15_000;
const expired = '二维码已失效，请返回后重新扫码。';

export function WeixinLoginSetup(props: { botId: string; onConfirmed: (account?: BotAccount) => void }) {
  const [image, setImage] = createSignal('');
  const [scanned, setScanned] = createSignal(false);
  const [error, setError] = createSignal('');
  const { botId } = props;
  const active = new AbortController();
  let flowId: string | undefined;
  let timer: number | undefined;

  function cancel() {
    if (!flowId) return;
    void cancelWeixinLogin(botId, flowId, AbortSignal.timeout(requestTimeout)).catch(() => {});
    flowId = undefined;
  }

  function poll(id: string) {
    timer = window.setTimeout(async () => {
      try {
        const signal = AbortSignal.any([active.signal, AbortSignal.timeout(requestTimeout)]);
        const result = await loadWeixinLogin(botId, id, signal);
        signal.throwIfAborted();
        if (result.status === 'expired') {
          setError(expired);
          return;
        }
        if (result.status === 'confirmed') {
          flowId = undefined;
          props.onConfirmed(result.account);
          return;
        }
        setScanned(result.status === 'scanned');
        poll(id);
      } catch (cause) {
        if (active.signal.aborted) return;
        const failure = errorDetails(cause);
        setError(failure.status === 404 ? expired : failure.message);
      }
    }, 1000);
  }

  onMount(async () => {
    try {
      const { toDataURL } = await import('qrcode');
      if (active.signal.aborted) return;
      // Keep the start response available after unmount so a late allocation can be canceled.
      const login = await startWeixinLogin(botId, AbortSignal.timeout(requestTimeout));
      flowId = login.id;
      if (active.signal.aborted) return cancel();
      const src = await toDataURL(login.qr_url, { width: 240 });
      if (active.signal.aborted) return;
      setImage(src);
      poll(login.id);
    } catch (cause) {
      cancel();
      if (!active.signal.aborted) setError(errorDetails(cause).message);
    }
  });
  onCleanup(() => {
    active.abort();
    window.clearTimeout(timer);
    cancel();
  });

  return (
    <Show
      when={error()}
      fallback={
        <div class={styles.fields}>
          <Show when={image()}>
            {(src) => <img class={styles.qr} src={src()} width="240" height="240" alt="微信登录二维码" />}
          </Show>
          <p role="status" class="empty-copy">
            {scanned()
              ? '已扫码，请在微信中确认。'
              : image()
                ? '请使用微信扫码。'
                : '正在获取微信登录二维码…'}
          </p>
        </div>
      }
    >
      {(error) => (
        <p class="form-error" role="alert">
          {error()}
        </p>
      )}
    </Show>
  );
}
