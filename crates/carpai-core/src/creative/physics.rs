use super::creative_code::CreativeCodeGenerator;

pub struct PhysicsSimulator {
    code_generator: CreativeCodeGenerator,
}

impl PhysicsSimulator {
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

    pub async fn simulate_physics(&self, prompt: &str) -> String {
        let enhanced_prompt = format!(
            r#"作为一个物理模拟编程专家，请根据以下需求生成完整的物理模拟代码：

需求：{}

要求：
1. 使用 Matter.js 或 Cannon.js 物理引擎
2. 创建完整可运行的HTML文件
3. 添加物理效果（重力、碰撞、摩擦）
4. 包含可视化
5. 代码要有详细注释

输出格式：直接输出代码，不要解释。"#,
            prompt
        );

        self.code_generator.generate_with_prompt(&enhanced_prompt).await
    }

    pub async fn simulate_ball_rotation(&self) -> String {
        let prompt = "创建一个小球沿着立方体边缘轨迹旋转的物理模拟";
        self.simulate_physics(prompt).await
    }

    pub async fn simulate_chimney_demolition(&self) -> String {
        let prompt = "模拟烟囱拆除的物理效果，包含：\n- 烟囱结构\n- 拆除动画\n- 碎片效果\n- 重力作用";
        self.simulate_physics(prompt).await
    }
}