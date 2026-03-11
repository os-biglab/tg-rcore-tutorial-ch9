# 第九章：外设与设备抽象

本章是一个面向**个性化教学实验教程**的新章节设计稿，主题聚焦于：**如何让教学内核逐步具备访问外设的能力**。

相较于前八章主要围绕进程、地址空间、文件、信号和并发展开，本章开始将关注点转移到 I/O 设备管理，尤其是以下三类问题：

1. **设备发现**：内核如何知道 UART、PLIC、VirtIO 外设位于哪些 MMIO 地址；
2. **设备抽象**：如何用统一的数据结构和 trait 描述“字符设备 / 块设备 / 显示设备 / 输入设备”；
3. **后续扩展**：如何在当前骨架基础上继续接入中断、DMA、图形显示、输入事件与系统调用。

本章并不试图一次性复制 `rCore-Tutorial-v3 ch9` 的全部复杂驱动，而是将其**裁剪并重构**成适合 `tg-*` 框架的教学起点：先把“可运行的块设备 / framebuffer / 输入 syscall / GUI demo”主链路搭起来，再把“更完整的图形库、阻塞输入和中断驱动 I/O”留给 `exercise.md` 扩展。

> **前置知识**：建议先完成第一章至第八章，尤其是虚拟内存、文件系统、线程并发与同步原语的内容。

## 练习任务（以教代学，学以致用）

- 学：阅读本章文档和源码，理解 MMIO、UART、PLIC、VirtIO 的角色；
- 教：尝试改进本章的设备抽象层，让后续章节更容易复用；
- 用：在本章骨架上继续扩展块设备、图形设备、输入设备，逐步接近图形化应用支持。

注：本章源码已经提供“可运行的基础外设内核”，并可在 QEMU 中直接弹出图形窗口运行 GUI 示例；`exercise.md` 则给出下一步应该由学生补完的增强功能。

## 项目结构

```
tg-rcore-tutorial-ch9/
├── .cargo/
│   └── config.toml     # 交叉编译目标与 QEMU runner
├── build.rs            # 写入链接脚本并创建教学用块设备镜像
├── Cargo.toml          # 项目配置
├── README.md           # 本文档
├── exercise.md         # 本章设计型作业说明
├── rust-toolchain.toml # Rust 工具链配置
├── test.sh             # 简化测试脚本（构建 / 运行）
└── src/
		├── main.rs         # 内核入口、地址空间建立、设备探测主流程
		├── boards.rs       # QEMU virt 平台 MMIO / IRQ 配置
		└── drivers/
				├── mod.rs      # 统一设备扫描逻辑
				└── uart.rs     # ns16550a 串口最小驱动

tg-rcore-tutorial-devices/
├── Cargo.toml
├── README.md
└── src/lib.rs          # 复用型设备常量、描述结构与 trait
```

## 源码阅读导航索引

建议按“平台常量 -> 设备抽象 -> 启动路径 -> 扩展练习”顺序阅读。

| 阅读顺序 | 文件 | 重点问题 |
|---|---|---|
| 1 | `tg-rcore-tutorial-devices/src/lib.rs` | 为什么要先定义统一设备描述与 trait？ |
| 2 | `src/boards.rs` | QEMU `virt` 平台有哪些关键 MMIO / IRQ 常量？ |
| 3 | `src/drivers/mod.rs` | 教学内核如何通过 VirtIO Header 完成“探测”而非“完整驱动”？ |
| 4 | `src/drivers/uart.rs` | 串口驱动最小实现是怎样直接读写寄存器的？ |
| 5 | `src/main.rs` | 地址空间建立后，设备扫描路径如何串起来？ |

## DoD 验收标准（本章完成判据）

- [ ] 能解释 MMIO 与普通内存访问的区别
- [ ] 能说明 UART / PLIC / VirtIO 在 QEMU `virt` 平台中的地址分布
- [ ] 能看懂 `DeviceRegistry` 与 `MmioDevice` 的作用
- [ ] 能运行本章内核并看到设备探测输出
- [ ] 能根据 `exercise.md` 规划后续的块设备 / 输入 / 图形扩展

## 概念-源码-测试三联表

| 核心概念 | 源码入口 | 自测方式 |
|---|---|---|
| 平台 MMIO 布局 | `src/boards.rs` | 能指出 UART、PLIC、8 个 VirtIO 槽位的地址 |
| 统一设备抽象 | `tg-rcore-tutorial-devices/src/lib.rs` | 能解释 `DeviceKind` / `MmioDevice` / `DeviceRegistry` |
| 图形窗口与 shell | `.cargo/config.toml`、`tg-rcore-tutorial-user/src/bin/initproc.rs` | `cargo run` 后出现 QEMU GUI 窗口并进入 shell |
| GUI 示例程序 | `tg-rcore-tutorial-user/src/bin/gui_*.rs` | 在 shell 中执行 `gui_shape` / `gui_snake` 等程序 |
| 串口最小驱动 | `src/drivers/uart.rs` | 能说明 LSR、THR、RBR 三类寄存器的作用 |

## 一、环境准备

### 1.1 安装 Rust 工具链

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source "$HOME/.cargo/env"
```

### 1.2 添加 RISC-V 64 编译目标

```bash
rustup target add riscv64gc-unknown-none-elf
```

### 1.3 安装 QEMU

Ubuntu / Debian：

```bash
sudo apt update
sudo apt install qemu-system-misc
```

## 二、编译与运行

### 2.1 编译

```bash
cargo build
```

`build.rs` 会自动写入链接脚本，并生成一个教学用 `device.img` 镜像供 VirtIO 块设备挂载。

### 2.2 运行

```bash
cargo run
```

QEMU runner 默认会附带：

- 1 个 VirtIO 块设备
- 1 个 VirtIO GPU 设备
- 1 个 VirtIO 键盘设备
- 1 个 VirtIO 鼠标设备

并且默认**不再关闭图形界面**，因此 `cargo run` 时会弹出 QEMU 显示窗口。

如果未设置 `CHAPTER` 环境变量，`initproc` 会默认进入 `user_shell`。此时可以在 shell 中手动运行 GUI 示例，例如：

- `gui_tri`
- `gui_shape`
- `gui_move`
- `gui_snake`
- `inputdev_event`

其中：

- `gui_tri` / `gui_shape` 用于静态绘图演示；
- `gui_move` 可使用 `W/A/S/D` 移动方块，`Enter` 退出；
- `gui_snake` 可使用 `W/A/S/D` 控制蛇移动，`Enter` 退出。
- `inputdev_event` 会打印解码后的输入事件，按 `Enter` 退出。

目前没有迁移 `tcp_simplehttp`、`udp` 等网络示例，因为当前 ch9 仍未提供网络设备与相应系统调用；它们更适合作为后续网络章节的内容。

### 2.3 简易测试

```bash
./test.sh base
./test.sh exercise
```

## 三、核心概念

### 3.1 为什么要单独讲“外设”？

在前几章中，内核已经具备：

- 进程与线程
- 地址空间与 Trap
- 文件与块设备文件系统
- 管道、信号与同步原语

但这些机制更多处理的是**CPU 与内存内部的抽象**。当我们希望系统真正与外界交互时，就必须面对外设：

- 串口负责字符输入输出；
- 块设备负责持久化存储；
- 图形设备负责显示；
- 键盘鼠标负责事件输入；
- PLIC 负责把中断送达 CPU。

也正因如此，设备驱动往往是操作系统中代码量最大、出错概率最高的一部分。

### 3.2 MMIO

本章延续 QEMU `virt` 平台模型。设备并不是通过特殊指令访问，而是通过**内存映射 I/O（MMIO）**暴露寄存器：

- UART：`0x1000_0000`
- VirtIO MMIO：`0x1000_1000` 开始，每个槽位步长 `0x1000`
- PLIC：`0x0c00_0000`

CPU 通过普通的读写指针配合 `read_volatile` / `write_volatile` 即可访问这些设备寄存器。

### 3.3 UART、PLIC 与 VirtIO 的角色分工

| 组件 | 作用 |
|---|---|
| UART | 最基础的人机交互接口，负责字符输入输出 |
| PLIC | 平台级中断控制器，决定哪个外设触发了中断 |
| VirtIO | 一类通用虚拟设备标准，可统一封装块设备、GPU、输入等 |

本章当前代码已经真正实现了 `UART` 最小驱动；而对 `VirtIO` 设备，则先实现“**探测与分类**”，把“完整驱动”放到作业扩展中完成。

### 3.4 为什么要先设计统一设备抽象？

若直接把所有逻辑都堆在 `main.rs` 中，很快会出现三个问题：

1. 设备地址、设备类型、设备能力耦合在一起；
2. 后续章节难以复用；
3. 用户态系统调用、文件系统、图形系统无法共享统一接口。

因此本章新建了公共 crate：`tg-rcore-tutorial-devices`，把以下内容先抽离出来：

- `MmioRegion`
- `DeviceKind`
- `MmioDevice`
- `DeviceRegistry`
- `CharDevice` / `BlockDevice` / `DisplayDevice` / `EventDevice`

这使得后续无论是实现真实块驱动、输入事件队列，还是设计 GUI syscall，都能建立在统一底座上。

## 四、代码解读

### 4.1 `tg-rcore-tutorial-devices/src/lib.rs`

这是本章新增的公共基础库，核心价值是：

- 把“平台常量”与“具体章节实现”解耦；
- 让 `ch9` 不是一次性临时代码，而是能服务后续章节的组件；
- 以 trait 形式预留后续驱动演进空间。

### 4.2 `src/boards.rs`

该文件描述 QEMU `virt` 平台的关键硬件视图：

- 统一列出需要映射的 MMIO 区域；
- 提供某个 VirtIO 槽位的地址和 IRQ 查询接口；
- 把“平台常量”集中管理，避免散落在驱动代码中。

### 4.3 `src/drivers/mod.rs`

这里实现的是一个**教学版设备扫描器**：

1. 先把 UART 和 PLIC 作为已知平台设备注册；
2. 再遍历 8 个 VirtIO MMIO 槽位；
3. 通过 `VirtIOHeader::verify()` 判断槽位是否存在真实设备；
4. 通过 `device_type()` 把设备分类为块、图形、输入、控制台、网络等类型。

这个设计刻意没有一上来就进入完整的 DMA / 中断 / 请求队列实现，因为本章首先要让学生建立“**设备如何被内核看见**”的整体认知。

### 4.4 `src/drivers/uart.rs`

这里给出了本章唯一一个真正落地的最小驱动：`ns16550a`。

它体现了最基础的 MMIO 驱动写法：

- 读 LSR 判断发送/接收是否就绪；
- 写 THR 发送字符；
- 读 RBR 获取字符。

这部分代码很适合拿来对比后续更复杂的 VirtIO 驱动：UART 主要是寄存器轮询，而 VirtIO 则涉及队列、DMA 和设备通知。

### 4.5 `src/main.rs`

主流程包括：

1. 清零 BSS；
2. 初始化控制台、日志、堆；
3. 构造并启用内核地址空间；
4. 映射 UART / PLIC / VirtIO 等 MMIO 区域；
5. 调用设备扫描器并打印结果；
6. 通过 UART 直接发送一行字符串，证明非 SBI 路径已经就位。

## 五、与 `rCore-Tutorial-v3 ch9` 的关系

本章参考了 `rCore-Tutorial-v3` 第九章关于外设管理的整体教学思路，但做了明确裁剪：

### 保留的思想

- 设备管理应从平台视角思考；
- UART / PLIC / VirtIO 是进入外设世界的关键起点；
- 外设抽象需要与中断、DMA、同步机制联合设计；
- 图形显示与输入事件最终会牵引出新的系统调用接口。

### 主动删减的复杂度

- 暂不在本章主体中直接实现完整 PLIC 驱动；
- 暂不接入真正的 trap 中断分发改造；
- 暂不一次性实现 GPU framebuffer 和 input 队列的全部细节；
- 暂不引入用户态 GUI syscall。

这样设计的目的是让本章先变成一个**易懂、可改、可继续扩展**的教学平台，而不是一上来就把学生淹没在完整设备驱动细节中。

## 六、本章小结

通过本章，你将建立如下认识：

1. 设备管理是操作系统从“内部抽象”走向“外部交互”的关键一步；
2. MMIO、IRQ、DMA 是设备驱动设计的三个关键词；
3. 真正实现设备驱动前，先设计统一抽象和平台常量，能显著降低后续复杂度；
4. `ch9` 当前是一个“设备探测 + 抽象层”内核骨架，后续练习将把它推进成更完整的 Device OS。

## 七、后续建议

- 先完成 [exercise.md](exercise.md) 中的两个扩展任务；
- 再考虑把 GPU / Input 能力通过 syscall 暴露给用户态；
- 如果继续扩展到个性化教程的后续章节，可以自然衔接：
	- 图形显示系统调用
	- 输入事件系统调用
	- 中断驱动块设备 I/O
	- 简单 GUI 应用或小游戏