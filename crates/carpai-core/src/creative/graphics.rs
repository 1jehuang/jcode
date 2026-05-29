use super::creative_code::CreativeCodeGenerator;

pub struct GraphicsGenerator {
    code_generator: CreativeCodeGenerator,
}

impl GraphicsGenerator {
    pub fn new() -> Self {
        Self {
            code_generator: CreativeCodeGenerator::new(),
        }
    }

    pub fn new_with_generator(generator: CreativeCodeGenerator) -> Self {
        Self {
            code_generator: generator,
        }
    }

    pub async fn generate_3d_scene(&self, prompt: &str) -> String {
        let enhanced_prompt = format!(
            r#"作为一个3D图形编程专家，请根据以下需求生成完整的Three.js代码：

需求：{}

要求：
1. 使用 Three.js 库
2. 创建完整可运行的HTML文件
3. 添加动画效果
4. 包含光照和材质
5. 添加交互控制（如旋转、缩放）
6. 代码要有详细注释

输出格式：直接输出代码，不要解释。"#,
            prompt
        );

        self.code_generator.generate_with_prompt(&enhanced_prompt).await
    }

    pub async fn generate_3d_earth(&self) -> String {
        let prompt = "创建一个3D地球可视化，包含：\n- 地球纹理\n- 大气层效果\n- 自转动画\n- 鼠标交互控制";
        self.generate_3d_scene(prompt).await
    }

    pub async fn generate_solar_system(&self) -> String {
        let prompt = "创建太阳系行星运转模拟，包含：\n- 太阳和八大行星\n- 各自的轨道\n- 不同的行星颜色和大小\n- 动画效果";
        self.generate_3d_scene(prompt).await
    }
}