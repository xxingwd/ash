# Linux 本机：复用 Bash 的 pipe 与 PTY 微基准

## 范围与结论

2026-12-04 本机实测：Linux x86_64 `7.0.0-31-generic`，GNU Bash `5.3.20`，Python `3.13.15`，时钟 tick 100 Hz。无网络、无竞品，使用同一 `/bin/bash --noprofile --norc` 非交互 shell、同一输入命令和输出数据。PTY 是 Python `os`/`pty` 创建的 **Linux PTY，不是 portable-pty 库基准**；没有其线程、调度、解析器或应用集成的开销。PTY slave 设置 raw，禁用 echo、行规程转换及输出换行转换；stderr 双方均丢弃到 `/dev/null`，不提供 controlling terminal，且 Bash 不以交互模式运行。因此这比较的是 AI-only 字节流场景，不代表具有终端语义、作业控制、窗口大小或交互提示的实际会话。

此轮 PTY 启动差异很小；短消息往返中位数多 0.014 ms；PTY 每会话主机少占 1 个 FD；32 个 Bash 的内存量级基本相同。该输出模式下 pipe 吞吐更高；所有数据仅说明本机、该负载一次运行，不是总体性能结论。

## 测量结果

时间用单调高精度时钟；p95 为排序后 nearest-rank 第 `ceil(0.95*n)` 个。每种模式先后各测 60 次启动，之后分别创建 32 个空闲 shell，在其中一个做 1000 次串行往返，最后在同一 shell 做 3 次吞吐。整个 pipe 组先于 PTY 组，不随机化，不是置信区间。启动包含创建 shell、发送 `printf 'READY\n'`、读到完整响应；往返发送 `printf 'OK\n'` 并读到完整输出，不包含启动和主动 sleep。

| 指标 | pipe | raw Linux PTY |
|---|---:|---:|
| 启动到首响应中位 / p95 (ms) | 2.374 / 2.652 | 2.419 / 2.665 |
| 串行低流量往返中位 / p95 (ms) | 0.017 / 0.020 | 0.031 / 0.038 |
| 1 空闲 shell RSS / PSS / 私有 (KiB) | 3796 / 775 / 468 | 3672 / 807 / 488 |
| 32 空闲 shell RSS / PSS / 私有合计 (KiB) | 120940 / 17037 / 14964 | 120860 / 16873 / 14812 |
| 主机进程 FD 增量：1 / 32 个 shell | 2 / 64 | 1 / 32 |

私有 = `/proc/<pid>/smaps_rollup` 的 `Private_Clean + Private_Dirty`；RSS 合计重复计算共享页，PSS 按映射者分摊，单 shell 在创建其余 shell **之前**测，32 个的合计在全部启动后测；PSS 也受系统中其他映射者影响。这是 shell 进程的内存占用，而非包含内核 pipe/PTY 缓冲、Python host、线程栈和页缓存的全系统内存增量。FD 只统计 Python host 中相对启动前增加的数量；pipe 的 stdin/stdout 各一个 FD，PTY 复用一个 master，stderr 未单独建立 pipe；不包括子进程和内核对象。

吞吐命令在 shell 内用 builtin `printf` 循环写出 20,000 × 128 字节（2.441 MiB），然后写结束标记；接收端验证完整内容。墙钟、吞吐和 CPU 分别为：

| 模式 | 墙钟 s（3 次） | MiB/s（3 次） | Bash CPU s（3 次） | Python host CPU s（3 次） |
|---|---|---|---|---|
| pipe | 0.090, 0.089, 0.091 | 26.99, 27.42, 26.80 | 0.09, 0.09, 0.09 | 0.069, 0.071, 0.075 |
| PTY | 0.102, 0.109, 0.106 | 23.86, 22.45, 23.13 | 0.11, 0.10, 0.10 | 0.082, 0.083, 0.080 |

CPU 包含进程用户态和内核态：Bash 从 `/proc/<pid>/stat` 的 utime+stime 差值获取，100 Hz 粒度在约 0.1 秒测试中很粗；host 由 Python `process_time()` 获取，包含构造、读取、校验这些测量开销；两者可能并行，不能相加当作墙钟。该负载主要受 Bash builtin 循环和 Python 读取影响，不是传输带宽上限，也未计其他内核工作线程 CPU。未控制 CPU 亲和性、系统负载、缓存及频率；吞吐只有 3 次，尾部延迟和跨主机结果不可据此推断。

## 复现

需要 Linux `/proc`、Python 3 和 `/bin/bash`；无需额外包。以下脚本仅创建子 shell；每个结束后 wait 回收，异常时也会清理已登记的 shell，shell 在 2 秒内未正常退出会被 kill 并 wait。脚本本身无网络和持久数据；使用临时目录并在退出时删除：

```bash
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cat > "$tmp/bench.py" <<'PY'
import os, pty, tty, subprocess, time, select, statistics, resource, json, gc

NSTART=60; NRUN=1000; COUNT=32; LOOPS=20000; BLOCK='x'*128

def percentile(xs, p):
    a=sorted(xs); return a[max(0, __import__('math').ceil(p*len(a))-1)]
def stats(xs): return {'median':round(statistics.median(xs),3),'p95':round(percentile(xs,.95),3)}
def cpu(pid):
    s=open(f'/proc/{pid}/stat').read().rsplit(')',1)[1].split(); return (int(s[11])+int(s[12]))/os.sysconf('SC_CLK_TCK')
def mem(pid):
    d={}
    with open(f'/proc/{pid}/smaps_rollup') as f:
        for l in f:
            p=l.split()
            if len(p)>=2 and p[0] in ('Rss:','Pss:','Private_Clean:','Private_Dirty:'): d[p[0][:-1]]=int(p[1])
    return d['Rss'],d['Pss'],d['Private_Clean']+d['Private_Dirty']
class Shell:
    def __init__(self, mode):
        self.mode=mode; self.buf=bytearray(); self.p=None; self.r=None; self.w=None
        try:
            if mode=='pty':
                master,slave=pty.openpty()
                try:
                    tty.setraw(slave)
                    self.p=subprocess.Popen(['/bin/bash','--noprofile','--norc'],stdin=slave,stdout=slave,stderr=subprocess.DEVNULL,close_fds=True)
                finally: os.close(slave)
                self.r=self.w=master
            else:
                self.p=subprocess.Popen(['/bin/bash','--noprofile','--norc'],stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL,bufsize=0,close_fds=True)
                self.r=self.p.stdout.fileno(); self.w=self.p.stdin.fileno()
        except BaseException:
            if mode=='pty' and 'master' in locals(): os.close(master)
            raise
    def send(self, b):
        while b:
            n=os.write(self.w,b); b=b[n:]
    def until(self, marker):
        deadline=time.monotonic()+15
        pos=0
        while True:
            found=self.buf.find(marker,pos)
            if found >= 0: break
            pos=max(0,len(self.buf)-len(marker)+1)
            ready,_,_=select.select([self.r],[],[],max(0,deadline-time.monotonic()))
            if not ready: raise TimeoutError('read')
            data=os.read(self.r,65536)
            if not data: raise EOFError()
            self.buf.extend(data)
        i=found+len(marker); out=bytes(self.buf[:i]); del self.buf[:i]; return out
    def close(self):
        if self.p is None: return
        if self.p.poll() is None:
            try: self.send(b'exit\n'); self.p.wait(timeout=2)
            except (OSError, subprocess.TimeoutExpired): self.p.kill(); self.p.wait()
        if self.mode=='pty': os.close(self.r)
        else: self.p.stdin.close(); self.p.stdout.close()

def start(mode):
    t=time.perf_counter_ns(); s=Shell(mode)
    try:
        s.send(b"printf 'READY\\n'\n"); assert s.until(b'READY\n')==b'READY\n'
        return s,(time.perf_counter_ns()-t)/1e6
    except BaseException:
        s.close()
        raise

def bench(mode):
    starts=[]
    for _ in range(NSTART):
        s,t=start(mode); starts.append(t); s.close()
    shells=[]
    try:
        fd0=len(os.listdir('/proc/self/fd'))
        shells.append(start(mode)[0]); single=mem(shells[0].p.pid); fd_single=len(os.listdir('/proc/self/fd'))-fd0
        for _ in range(COUNT-1): shells.append(start(mode)[0])
        fd1=len(os.listdir('/proc/self/fd'))
        ms=[mem(s.p.pid) for s in shells]
        s=shells[0]; lat=[]
        for _ in range(NRUN):
            t=time.perf_counter_ns(); s.send(b"printf 'OK\\n'\n"); assert s.until(b'OK\n')==b'OK\n'; lat.append((time.perf_counter_ns()-t)/1e6)
        samples=[]
        for _ in range(3):
            s.send(b':\n'); t0=time.perf_counter(); c0=cpu(s.p.pid); h0=time.process_time()
            s.send(f"for ((i=0;i<{LOOPS};i++)); do printf '{BLOCK}'; done; printf 'ENDMARK\\n'\n".encode())
            output=s.until(b'ENDMARK\n'); elapsed=time.perf_counter()-t0; shellcpu=cpu(s.p.pid)-c0; hostcpu=time.process_time()-h0
            assert output==b'x'*(128*LOOPS)+b'ENDMARK\n'
            samples.append({'seconds':round(elapsed,3),'MiB_s':round((128*LOOPS/1048576)/elapsed,2),'shell_cpu_s':round(shellcpu,3),'host_cpu_s':round(hostcpu,3)})
        return {'startup_ms':stats(starts),'rtt_ms':stats(lat),'memory_kib_sum_32':dict(zip(['rss','pss','private'],map(sum,zip(*ms)))),'memory_kib_single':dict(zip(['rss','pss','private'],single)),'host_fds_1_delta':fd_single,'host_fds_32_delta':fd1-fd0,'throughput':samples}
    finally:
        for s in shells: s.close()

if __name__=='__main__':
    print('pipe',json.dumps(bench('pipe')),flush=True)
    print('pty',json.dumps(bench('pty')),flush=True)
PY
python3 "$tmp/bench.py"
```

## 参考

- Linux [`pty(7)`](https://man7.org/linux/man-pages/man7/pty.7.html)：PTY master/slave 和终端接口。
- Linux [`termios(3)`](https://man7.org/linux/man-pages/man3/termios.3.html)：raw 模式及 echo、输入输出处理。
- Linux [`proc_pid_smaps(5)`](https://man7.org/linux/man-pages/man5/proc_pid_smaps.5.html) 和 [`proc_pid_stat(5)`](https://man7.org/linux/man-pages/man5/proc_pid_stat.5.html)：内存字段及 CPU tick。
- Python [`pty`](https://docs.python.org/3/library/pty.html)、[`tty`](https://docs.python.org/3/library/tty.html) 和 [`time.process_time`](https://docs.python.org/3/library/time.html#time.process_time)：本脚本所用接口。
