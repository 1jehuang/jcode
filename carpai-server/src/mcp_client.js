/**
 * CarpAI ↔ Ruflo MCP 桥接客户端
 *
 * CarpAI Server 通过此文件调用原生 Ruflo 的 MCP 协议。
 * 用法：
 *   const ruflo = require('./mcp_client');
 *   const plan = await ruflo.planTask("重构 auth 模块");
 */

const { spawn } = require('child_process');
const path = require('path');

const RUFLO_DIR = path.resolve(__dirname, '../../ruflo-core');
const RUFLO_MCP_ENDPOINT = process.env.RUFLO_MCP_ENDPOINT || 'http://localhost:3456';

/**
 * MCP 调用封装
 */
async function callMcp(method, params = {}) {
    const request = {
        jsonrpc: '2.0',
        id: Date.now(),
        method: 'tools/call',
        params: {
            name: method,
            arguments: params,
        },
    };

    const response = await fetch(RUFLO_MCP_ENDPOINT, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(request),
    });

    const json = await response.json();
    if (json.error) {
        throw new Error(`Ruflo MCP error: ${json.error.message}`);
    }

    // 解析 MCP 响应中的 text content
    const content = json.result?.content?.[0]?.text;
    return content ? JSON.parse(content) : json.result;
}

/**
 * 任务规划：调用 Ruflo GOAP 引擎
 */
async function planTask(goal, context = '') {
    return callMcp('plan_task', { goal, context, max_steps: 10 });
}

/**
 * 启动智能体群
 */
async function spawnSwarm(task, agentCount = 3) {
    return callMcp('swarm_init', { task, agent_count: agentCount });
}

/**
 * 查询记忆
 */
async function queryMemory(query, limit = 5) {
    return callMcp('memory_store', {
        action: 'search',
        query,
        limit,
    });
}

/**
 * 联邦通信：查询其他节点
 */
async function federationQuery(targetOrg, message) {
    return callMcp('federation_query', { target_org: targetOrg, message });
}

// ── 导出 ──
module.exports = {
    planTask,
    spawnSwarm,
    queryMemory,
    federationQuery,
    callMcp,
    RUFLO_DIR,
    RUFLO_MCP_ENDPOINT,
};

// ── CLI 模式（直接运行测试）──
if (require.main === module) {
    (async () => {
        console.log('CarpAI ↔ Ruflo MCP Bridge');
        console.log('Ruflo dir:', RUFLO_DIR);
        console.log('MCP endpoint:', RUFLO_MCP_ENDPOINT);

        try {
            const plan = await planTask('测试：重构 auth.rs 模块');
            console.log('✅ Ruflo 连接成功');
            console.log('任务计划:', JSON.stringify(plan, null, 2));
        } catch (e) {
            console.log('⚠️  Ruflo MCP 未启动，桥接就绪但无响应');
            console.log('   启动 Ruflo: cd ruflo-core && npx ruflo mcp start');
        }
    })();
}
