//! CarpAI 插件协议 — carpai-desk 插件标准 trait
//!
//! 所有 AI 面板组件实现此 trait, 由编辑器统一管理生命周期。

/// 插件状态
#[derive(Debug, Clone, PartialEq)]
pub enum PluginState {
    Unloaded,
    Loaded,
    Active,
    Suspended,
}

/// 插件 trait — 对标 VS Code Extension API 的核心功能
pub trait CarpAiPlugin: Send + Sync {
    fn name(&self) -> &str;
    fn version(&self) -> &str;

    /// 加载时调用
    fn on_load(&mut self) {}
    /// 卸载时调用
    fn on_unload(&mut self) {}
    /// 激活时调用 (Tab 切换到此面板)
    fn on_activate(&mut self) {}
    /// 挂起时调用 (Tab 切换离开)
    fn on_suspend(&mut self) {}

    // 键盘快捷键
    fn default_keys(&self) -> Vec<(String, String)> { vec![] }
}

/// 插件注册表
pub struct PluginRegistry {
    plugins: Vec<Box<dyn CarpAiPlugin>>,
}

impl PluginRegistry {
    pub fn new() -> Self { Self { plugins: Vec::new() } }

    pub fn register(&mut self, plugin: Box<dyn CarpAiPlugin>) {
        self.plugins.push(plugin);
    }

    pub fn count(&self) -> usize { self.plugins.len() }

    pub fn iter(&self) -> impl Iterator<Item = &Box<dyn CarpAiPlugin>> {
        self.plugins.iter()
    }
}
