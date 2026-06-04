# CarpAI 战略重构方案

## 三产品线定位（修正版）

| 维度 | server-enterprise | server-team | Desktop |
|------|------------------|-------------|---------|
| 目标用户 | 200→200K 程序员 | ≤24人小团队 | 对标 Cursor |
| 许可证 | 按节点/seat | $200/年固定 | 免费社区版 |
| 构建命令 | `--features server-enterprise` | `--features server-team` | 独立 crate |
| 部署 | 多机集群 | 共享GPU服务器 | 本地桌面 |

### 能力累积表（修正后）

| 能力 | 个人CLI | server-team | enterprise | 说明 |
|------|:------:|:----------:|:----------:|------|
| 操作审计 | ✅ | ✅ | ✅ | 排错/回溯，everyone needs |
| Worktree隔离 | ✅ | ✅ | ✅ | AgentIsolationEngine always-in |
| Sandbox(Docker) | ✅ | ✅ | ✅ | 运行时决定，非编译期禁用 |
| Remote GPU | ❌ | ✅ | ✅ | 团队共享GPU |
| 等保合规审计 | ❌ | ❌ | ✅ | 链式密封+180天+角色分离 |
| 多租户RBAC | ❌ | ❌ | ✅ | 企业必需 |
| 媒体分析引擎 | ❌ | ❌ | ✅ | Whisper/OCR/视频 |
| 联邦调度 | ❌ | ❌ | ✅ | 跨云/多控制面 |

## 企业版优先实现路线 (6个月)

### M1 (月1-2): 安全合规
- [ ] 等保2.0 三级基线: `crates/carpai-security/src/l3_baseline.rs`
  - 身份鉴别 (双因子) / 访问控制 (RBAC+ABAC) / 安全审计 / 入侵防范
- [ ] WAF 模块: `crates/carpai-security/src/waf.rs`
- [ ] DDoS 防护: `crates/carpai-security/src/ddos.rs`
  - 令牌桶 + 滑动窗口 + IP黑名单 + 自动流量清洗

### M2 (月2-3): 联邦调度 + IoT
- [ ] 联邦调度器: `crates/carpai-unified-scheduler/src/federation.rs`
  - 多控制面协商 / 工作负载迁移 / 跨云调度
- [ ] IoT 协议栈: `crates/carpai-iot/`
  - MQTT 5.0 + CoAP + 设备影子 + 规则引擎
- [ ] 智能调度增强: 物联网设备优先级 + GIS地理位置路由

### M3 (月3-4): 媒体分析 + 融合通讯
- [ ] 媒体引擎: `crates/carpai-media/`
  - Whisper 语音识别 / OCR 文字提取
  - 视频分析 (ffmpeg 帧抽取 + 模型推理)
  - 图表/网页截图分析
- [ ] 融合通讯: WebRTC + SIP + 实时音视频

### M4 (月4-5): 大数据 + GIS
- [ ] 大数据分析: ClickHouse/TimescaleDB 时序数据
  - 使用趋势 / 性能基线 / 异常检测
- [ ] GIS 支持: PostGIS + GeoJSON 路由

### M5 (月5-6): 系统自主维护
- [ ] 自愈系统: 节点故障自动迁移 / 负载自动均衡
- [ ] 容量预测: 基于历史数据的自动扩容
- [ ] 灰度发布: 模型热切换 / 配置热更新

## Desktop 优先实现路线 (3个月)

### D1: Tauri 基础框架
- [ ] 基于 Tauri 2.x + React 的跨平台桌面
- [ ] 文件树 + 代码编辑器 + 终端面板

### D2: AI 媒体识别
- [ ] 图片分析: 截图→模型→结构化输出
- [ ] 音频转录: Whisper 本地推理
- [ ] 网页分析: DOM 解析 + 截图 + 关键元素识别

### D3: 分布式算力节点
- [ ] 一键接入远程 GPU 节点
- [ ] 本地 Ollama + 远程多模型并行
- [ ] Skill 精选市场 (社区贡献)
