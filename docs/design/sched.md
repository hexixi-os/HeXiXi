# hx-sched 与 SMP 任务调度设计

## 1. 模块定位与边界

`hx-sched` 位于 Layer 0，只依赖 `core` 和 `alloc`。它负责 FIFO 就绪队列和轮转时间片。内核的 `task` 子系统负责 CPU 选择、任务状态迁移、时钟、IPI 和切栈。CPU 采用启动时建立的在线集合。实时策略、CPU 热插拔和 cpuset 控制组属于其他模块的演进范围。

## 2. 核心数据结构与公开 Trait 契约

- `RunQueue<T>` 接收可复用的 `QueueEntry<T>`。本地从队头取任务，远端从队尾选取首个通过谓词的任务。按条件移除时保持其他节点的顺序。
- `Scheduler` 接收架构换算后的时钟 tick。`RoundRobin` 按 5 ms 时间片判断抢占，支持时钟回绕。
- TCB 保存线程有效亲和性、上次执行 CPU 和队列所在 CPU。初始化的任务使用在线 CPU 掩码，fork 和 clone 继承调用线程的掩码。每个 TCB 在创建时分配一个可复用的就绪节点。
- `sched_setaffinity` 按线程 ID 更新掩码，ID 0 指调用线程。有效集合为请求与在线掩码的交集，交集为空返回 `EINVAL`。`sched_getaffinity` 写回一个机器字。

## 3. 并发模型与锁序

- 每核 `PerCpu<IrqSpinLock<LocalRunQueue>>` 是 Level 7 叶子锁。队列内仅移动预分配节点、读取原子亲和性并更新本核原子队长。窃取逐核 `try_lock`，每次只访问一把队列锁。
- TCB 调度状态属于 Level 6。入队和重定位按 TCB → 单个队列的顺序执行。出队后释放队列锁，再在 TCB 锁内校验状态和有效亲和性。节点及任务的引用析构发生在队列锁外。
- 指定 CPU 的队列锁将发布 idle 和入队串行化。远端入队者如观察并清除 idle 标记，在释放锁后向该核发送 IPI。远端忙核的队列首次非空也会收到 IPI。IPI 路径在时间片已满时抢占，否则缩短本地定时器期限。空闲栈处理定时器后检查本地队列，最后在屏蔽全局中断的状态下进入低功耗指令，由挂起中断唤醒。
- `PostSwitch::{Requeue, Parked, Recycle}` 仍在空闲栈上执行。旧核切栈完成后才清除 `on_cpu`，再入队或释放旧任务。切栈时锁深度为零。定时睡眠沿用许可感知的阻塞路径，保留定时器在切栈前发出的唤醒。

## 4. 关键机制与边界条件

负载为队列长度加当前执行任务数。优先选择有效集合中负载最低的核，允许上次执行核在最轻核已忙且负载只差一个时继续保留局部性。空闲核扫描在线队列，每次窃取一个允许在本核执行的任务。调度器从 TCB 的权威亲和性再次校验窃取结果，覆盖与设置亲和性并发的窗口。

运行中的调用线程若排除当前核，立即经 `PostSwitch::Requeue` 迁移。其他运行中的目标线程由 IPI 请求检查，在下一次用户态返回边界迁移。阻塞中的线程使用新掩码选择唤醒目标。已出队但尚未派发的线程由派发方重新校验掩码。

`/proc/schedstat` 为每个在线 CPU 提供 `dispatches`、`steals`、`ipi_wakes`、`migrations` 和 `idle_entries`。迁移计入实际接收任务的 CPU，IPI 唤醒计入目标 CPU。计数以原子快照读取。

## 5. 验证与回归门禁

- 宿主机运行 `cargo test -p hx-sched -p hx-abi -p hx-sync -p hx-mm-types -p hx-arch -p hx-driver-core -p hx-vfs-core -p easy-fs`。
- 构建 RV64、LA64 各自的单核和 SMP 内核。运行 SMP、SMP scale（2/4/8 核）、pipe wait（单核/双核）、fork CoW、pthread ABI 和双架构单核/双核官方 `basic --strict`。
- 亲和性专项使用 `getcpu` 检查绑定、迁移和继承。吞吐对照使用 `smp_scale.c` 的固定工作量及来宾单调时钟。
