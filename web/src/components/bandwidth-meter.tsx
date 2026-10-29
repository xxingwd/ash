import { createSignal, onCleanup, onMount } from 'solid-js';
import { bandwidth } from '../bandwidth';
import { Icon } from './icon';
import styles from './bandwidth-meter.module.css';

function bytes(value: number) {
  const units = ['B', 'KiB', 'MiB', 'GiB'];
  const unit = Math.min(Math.floor(Math.log2(Math.max(1, value)) / 10), units.length - 1);
  return `${(value / 1024 ** unit).toFixed(unit ? 1 : 0)} ${units[unit]}`;
}

export function BandwidthMeter() {
  const [usage, setUsage] = createSignal(bandwidth.sample());
  onMount(() => {
    const timer = setInterval(() => setUsage(bandwidth.sample()), 1000);
    onCleanup(() => clearInterval(timer));
  });
  const detail = () =>
    `本页连接累计：下载 ${bytes(usage().received)}，上传 ${bytes(usage().sent)}。统计消息载荷，不含文件、终端及传输协议开销。`;
  return (
    <footer class={styles.meter} aria-label="连接带宽" title={detail()}>
      <span aria-label={`下载 ${bytes(usage().receiveRate)}/s`}>
        <Icon name="down" />
        {bytes(usage().receiveRate)}/s
      </span>
      <span aria-label={`上传 ${bytes(usage().sendRate)}/s`}>
        <Icon name="up" />
        {bytes(usage().sendRate)}/s
      </span>
      <span>累计 {bytes(usage().received + usage().sent)}</span>
    </footer>
  );
}
