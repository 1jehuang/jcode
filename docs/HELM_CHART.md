# CarpAI Helm Chart

> 私有 Kubernetes 部署，适用于 server-team 和 server-enterprise 产品形态

**Chart 版本**: 0.1.0 | **目标 K8s 版本**: 1.28+

---

## 快速部署

```bash
# 添加 Helm repo (私有)
helm repo add carpai https://charts.carpai.dev
helm repo update

# server-team (小团队版)
helm install carpai carpai/carpai \
  --set mode=team \
  --set persistence.db.storageClass=ssd \
  --namespace carpai --create-namespace

# server-enterprise (企业版)
helm install carpai carpai/carpai \
  --set mode=enterprise \
  --set persistence.db.storageClass=ssd \
  --set ingress.host=carpai.example.com \
  --set security.l3Compliance=true \
  --namespace carpai --create-namespace
```

---

## values.yaml 重要参数

| 参数 | 默认值 | 说明 |
|------|--------|------|
| `mode` | `team` | `team` / `enterprise` |
| `replicaCount` | `2` | Pod 副本数 |
| `image.tag` | `latest` | 镜像标签 |
| `persistence.db.size` | `20Gi` | PostgreSQL 存储 |
| `persistence.cache.size` | `10Gi` | Redis 缓存存储 |
| `ingress.enabled` | `true` | 启用 Ingress |
| `gpu.enabled` | `false` | GPU 节点调度 |
| `gpu.nodeSelector` | `{}` | GPU 节点选择器 |
| `security.l3Compliance` | `false` | 等保三级基线 |

---

## 架构

```
                    ┌──────────────┐
                    │   Ingress    │  (TLS termination)
                    └──────┬───────┘
                           │
              ┌────────────┼────────────┐
              ▼            ▼            ▼
        ┌──────────┐ ┌──────────┐ ┌──────────┐
        │  Server  │ │  Server  │ │  Worker  │  (StatefulSet)
        │  gRPC    │ │  REST    │ │  GPU     │
        │  :9090   │ │  :8080   │ │  infer   │
        └────┬─────┘ └────┬─────┘ └────┬─────┘
             │            │            │
             └────────────┼────────────┘
                          │
              ┌───────────┼───────────┐
              ▼           ▼           ▼
        ┌──────────┐ ┌──────────┐ ┌──────────┐
        │PostgreSQL│ │  Redis   │ │  PVC     │
        │(sessions)│ │ (cache)  │ │ (models) │
        └──────────┘ └──────────┘ └──────────┘
```

---

## Chart 目录结构

```
helm/carpai/
├── Chart.yaml
├── values.yaml
├── values-team.yaml          # 小团队版覆盖
├── values-enterprise.yaml    # 企业版覆盖
├── templates/
│   ├── deployment.yaml       # 主 Deployment
│   ├── service.yaml          # gRPC + REST Service
│   ├── ingress.yaml          # Ingress + TLS
│   ├── configmap.yaml        # CarpAI 配置
│   ├── pvc.yaml              # 持久卷声明
│   ├── hpa.yaml              # 水平自动扩缩
│   ├── serviceaccount.yaml   # RBAC
│   ├── networkpolicy.yaml    # 网络策略 (等保三级)
│   └── NOTES.txt             # 部署后提示
└── README.md
```

---

## gRPC负载均衡 (with linkerd)

```yaml
# linkerd 服务网格配置
apiVersion: linkerd.io/v1alpha2
kind: Server
metadata:
  name: carpai-grpc
spec:
  port: 9090
  proxyProtocol: grpc
```

---

## 监控集成

```yaml
# 自动创建 ServiceMonitor (Prometheus Operator)
apiVersion: monitoring.coreos.com/v1
kind: ServiceMonitor
metadata:
  name: carpai
spec:
  endpoints:
    - port: metrics
      path: /metrics
      interval: 30s
```

---

## 生产检查清单

- [ ] `mountPath` 使用 `ReadWriteOnce` PVC (模型权重)
- [ ] `resources.limits` 已正确设置 (CPU ≥ 4, Memory ≥ 8Gi)
- [ ] Redis 已配置 `appendonly yes`
- [ ] PostgreSQL 已配置 `shared_buffers ≥ 256MB`
- [ ] `securityContext` 使用非 root 用户 (UID 1000)
- [ ] Ingress 已配置 TLS 证书
- [ ] `livenessProbe` 和 `readinessProbe` 已启用
