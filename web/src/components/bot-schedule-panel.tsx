import { Show } from 'solid-js';
import { BotSchedules } from './bot-schedules';

/** A changed Bot is a new resource lifetime, including its pending requests and drafts. */
export function BotSchedulePanel(props: { botId: string; version: string | undefined }) {
  return (
    <Show when={props.botId} keyed>
      {(botId) => <BotSchedules botId={botId} observe={() => props.version} />}
    </Show>
  );
}
