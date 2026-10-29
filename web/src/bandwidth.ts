type Direction = 'received' | 'sent';

/** Temporary RPC payload meter; no timers or reactive updates on the transport path. */
export class Bandwidth {
  private readonly encoder = new TextEncoder();
  private readonly totals = { received: 0, sent: 0 };
  private previous = { received: 0, sent: 0, at: performance.now() };

  record(direction: Direction, text: string) {
    this.totals[direction] += this.encoder.encode(text).byteLength;
  }

  sample() {
    const at = performance.now();
    const seconds = (at - this.previous.at) / 1000;
    const rate = (direction: Direction) =>
      seconds > 0 ? (this.totals[direction] - this.previous[direction]) / seconds : 0;
    const result = { ...this.totals, receiveRate: rate('received'), sendRate: rate('sent') };
    if (seconds > 0) this.previous = { ...this.totals, at };
    return result;
  }
}

export const bandwidth = new Bandwidth();
