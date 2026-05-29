//! Creative Code Generator
//!
//! Provides creative code generation capabilities inspired by Qwencode.
//! This module integrates with real LLM APIs to generate creative code,
//! including 3D graphics, physics simulation, and other creative code templates.
//! Uses intelligent model management based on system memory.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use crate::creative::model_manager::{
    ModelManager, DeploymentMode, TaskComplexity, ModelConfig,
};

/// Creative code generator with intelligent model selection
pub struct CreativeCodeGenerator {
    /// Model manager instance
    model_manager: Option<ModelManager>,
    /// Fallback mode - use templates only
    fallback_mode: bool,
}

impl CreativeCodeGenerator {
    /// Create new creative code generator with default settings (standalone mode)
    pub fn new() -> Self {
        Self::with_mode(DeploymentMode::Standalone)
    }

    /// Create new creative code generator with specific deployment mode
    pub fn with_mode(mode: DeploymentMode) -> Self {
        let model_manager = match ModelManager::new(mode) {
            Ok(mut mm) => {
                if let Err(e) = mm.initialize() {
                    tracing::warn!("Failed to initialize model manager: {}", e);
                    None
                } else {
                    Some(mm)
                }
            }
            Err(e) => {
                tracing::warn!("Failed to create model manager: {}", e);
                None
            }
        };

        Self {
            model_manager,
            fallback_mode: model_manager.is_none(),
        }
    }

    /// Generate creative code with automatic model selection
    pub async fn generate_creative_code(&self, prompt: &str) -> String {
        let task_complexity = Self::classify_task(prompt);

        tracing::info!("任务复杂度: {:?}, 提示词: {}", task_complexity, prompt);

        // 尝试使用模型管理器
        if let Some(ref mm) = self.model_manager {
            // 由于ModelManager是可变的，我们需要这里的实现 - 实际项目中应该用Arc<Mutex>
            // 这里简化实现，先尝试环境变量方式
            if let Ok(result) = self.try_generate_with_env(prompt, task_complexity).await {
                return result;
            }
        }

        // Fallback to templates
        tracing::info!("使用模板模式生成代码");
        self.generate_with_templates(prompt).await
    }

    /// Try to generate with environment variable based configuration
    async fn try_generate_with_env(&self, prompt: &str, task_complexity: TaskComplexity) -> Result<String> {
        // 先尝试获取模型配置
        let config = Self::get_model_config(task_complexity)?;

        let system_prompt = match task_complexity {
            TaskComplexity::Light => Self::summarization_system_prompt(),
            _ => Self::creative_code_system_prompt(),
        };

        Self::call_llm(&config, system_prompt, prompt).await
    }

    /// Get model config based on task complexity and environment
    fn get_model_config(task_complexity: TaskComplexity) -> Result<ModelConfig> {
        match task_complexity {
            TaskComplexity::Light => {
                // 优先尝试 TinyLlama
                if let Ok(port) = std::env::var("TINYLLAMA_PORT") {
                    return Ok(ModelConfig {
                        port: port.parse()?,
                        model_name: std::env::var("TINYLLAMA_MODEL")
                            .unwrap_or_else(|_| "TinyLlama-1.1B-Chat-v1.0-GGUF".to_string()),
                        api_url: std::env::var("TINYLLAMA_API_URL")
                            .unwrap_or_else(|_| format!("http://localhost:{}/v1", port)),
                        api_key: None,
                    });
                }
            }
            _ => {
                // 复杂任务优先尝试 Qwen3.5-4B
                if let Ok(port) = std::env::var("LLAMACPP_PORT") {
                    return Ok(ModelConfig {
                        port: port.parse()?,
                        model_name: std::env::var("LLAMACPP_MODEL")
                            .unwrap_or_else(|_| "Qwen3.5-4B-GGUF".to_string()),
                        api_url: std::env::var("LLAMACPP_API_URL")
                            .unwrap_or_else(|_| format!("http://localhost:{}/v1", port)),
                        api_key: None,
                    });
                }

                // 其次尝试 DeepSeek API
                if let Ok(api_key) = std::env::var("DEEPSEEK_API_KEY") {
                    return Ok(ModelConfig {
                        port: 443,
                        model_name: std::env::var("DEEPSEEK_MODEL")
                            .unwrap_or_else(|_| "deepseek-chat".to_string()),
                        api_url: std::env::var("DEEPSEEK_API_BASE")
                            .unwrap_or_else(|_| "https://api.deepseek.com/v1".to_string()),
                        api_key: Some(api_key),
                    });
                }
            }
        }

        anyhow::bail!("No suitable model configuration found")
    }

    /// Classify task complexity based on prompt
    pub fn classify_task(prompt: &str) -> TaskComplexity {
        let lower = prompt.to_lowercase();

        // Lightweight task indicators
        let light_indicators = [
            "summary", "summarize", "摘要", "validate", "校验", "check",
            "检查", "review", "简短", "simple", "short", "quick",
        ];
        for indicator in light_indicators {
            if lower.contains(indicator) {
                return TaskComplexity::Light;
            }
        }

        // Complex task indicators
        let complex_indicators = [
            "3d", "three.js", "webgl", "physics", "particle", "game",
            "创建", "生成", "创意", "复杂", "animate", "animation",
            "simulation", "interactive", "canvas", "opengl", "directx",
        ];
        for indicator in complex_indicators {
            if lower.contains(indicator) {
                return TaskComplexity::Complex;
            }
        }

        // Default to medium for most tasks
        TaskComplexity::Medium
    }

    /// Generate with explicit task complexity
    pub async fn generate_with_prompt(&self, prompt: &str) -> Result<String> {
        let result = self.generate_creative_code(prompt).await;
        Ok(result)
    }

    /// Validate code using lightweight model
    pub async fn validate_code(&self, code: &str) -> Result<String> {
        let validation_prompt = format!(
            "请验证以下HTML/JavaScript代码的正确性，如果有明显错误请修复，否则原样返回：\n\n{}",
            code
        );

        if let Ok(result) = self.try_generate_with_env(&validation_prompt, TaskComplexity::Light).await {
            Ok(result)
        } else {
            Ok(code.to_string())
        }
    }

    /// Summarize code using lightweight model
    pub async fn summarize_code(&self, code: &str) -> Result<String> {
        let summary_prompt = format!(
            "请总结以下创意代码的功能和特点：\n\n{}",
            code
        );

        if let Ok(result) = self.try_generate_with_env(&summary_prompt, TaskComplexity::Light).await {
            Ok(result)
        } else {
            Ok("无法总结：未配置辅助模型".to_string())
        }
    }

    /// Creative code generation system prompt
    fn creative_code_system_prompt() -> &'static str {
        r#"你是一个创意代码生成专家。根据用户的提示词，生成一个完整的、可运行的HTML/JavaScript代码文件。

要求：
1. 生成完整的HTML文件，包含<!DOCTYPE html>到</html>
2. 代码要有创意、美观、交互性强
3. 使用现代CSS动画和JavaScript
4. 如果提示涉及3D，使用Three.js CDN
5. 如果涉及物理模拟，使用Canvas 2D物理引擎
6. 只返回代码，不要解释，不要markdown包裹"#
    }

    /// Summarization/lightweight task system prompt
    fn summarization_system_prompt() -> &'static str {
        r#"你是一个助手，负责处理轻量级任务如摘要、验证和简短回答。请简洁高效地回应。"#
    }

    /// Call LLM API with given config
    async fn call_llm(config: &ModelConfig, system_prompt: &str, user_prompt: &str) -> Result<String> {
        let client = reqwest::Client::new();

        #[derive(Serialize)]
        struct ChatRequest {
            model: String,
            messages: Vec<Message>,
            temperature: f64,
            max_tokens: u32,
        }

        #[derive(Serialize)]
        struct Message {
            role: String,
            content: String,
        }

        let request = ChatRequest {
            model: config.model_name.clone(),
            messages: vec![
                Message { role: "system".to_string(), content: system_prompt.to_string() },
                Message { role: "user".to_string(), content: user_prompt.to_string() },
            ],
            temperature: 0.8,
            max_tokens: 8192,
        };

        let url = format!("{}/chat/completions", config.api_url);

        let mut req = client
            .post(&url)
            .header("Content-Type", "application/json")
            .json(&request);

        if let Some(api_key) = &config.api_key {
            req = req.header("Authorization", format!("Bearer {}", api_key));
        }

        let response = req.send().await?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            anyhow::bail!("LLM API error: {} - {}", status, body);
        }

        #[derive(Deserialize)]
        struct ChatResponse {
            choices: Vec<Choice>,
        }

        #[derive(Deserialize)]
        struct Choice {
            message: ResponseMessage,
        }

        #[derive(Deserialize)]
        struct ResponseMessage {
            content: String,
        }

        let chat_response: ChatResponse = response.json().await?;

        chat_response
            .choices
            .first()
            .map(|c| c.message.content.clone())
            .context("Empty response from LLM")
    }

    /// Generate using templates (fallback)
    async fn generate_with_templates(&self, prompt: &str) -> String {
        let lower_prompt = prompt.to_lowercase();

        if lower_prompt.contains("3d") || lower_prompt.contains("three.js") || lower_prompt.contains("webgl") {
            self.generate_3d_template(prompt).await
        } else if lower_prompt.contains("particle") || lower_prompt.contains("物理") || lower_prompt.contains("physics") {
            self.generate_physics_template(prompt).await
        } else if lower_prompt.contains("game") || lower_prompt.contains("游戏") {
            self.generate_game_template(prompt).await
        } else if lower_prompt.contains("animation") || lower_prompt.contains("动画") {
            self.generate_animation_template(prompt).await
        } else {
            self.generate_general_template(prompt).await
        }
    }

    /// Generate 3D template
    async fn generate_3d_template(&self, prompt: &str) -> String {
        let html = format!(
r#"<!DOCTYPE html>
<html>
<head>
    <meta charset="UTF-8">
    <title>3D Creative Scene</title>
    <style>
        body {{ margin: 0; overflow: hidden; background: #000; }}
        canvas {{ display: block; }}
    </style>
</head>
<body>
    <script src="https://cdnjs.cloudflare.com/ajax/libs/three.js/r128/three.min.js"></script>
    <script>
        // Scene based on prompt: {prompt}
        const scene = new THREE.Scene();
        const camera = new THREE.PerspectiveCamera(75, window.innerWidth / window.innerHeight, 0.1, 1000);
        const renderer = new THREE.WebGLRenderer({{ antialias: true }});
        renderer.setSize(window.innerWidth, window.innerHeight);
        document.body.appendChild(renderer.domElement);
        
        const ambientLight = new THREE.AmbientLight(0x404040, 0.6);
        scene.add(ambientLight);
        const directionalLight = new THREE.DirectionalLight(0xffffff, 1);
        directionalLight.position.set(5, 5, 5);
        scene.add(directionalLight);
        
        const geometry = new THREE.TorusKnotGeometry(1, 0.4, 100, 16);
        const material = new THREE.MeshPhongMaterial({{ 
            color: 0x00ff88,
            shininess: 100
        }});
        const torusKnot = new THREE.Mesh(geometry, material);
        scene.add(torusKnot);
        
        camera.position.z = 5;
        
        function animate() {{
            requestAnimationFrame(animate);
            torusKnot.rotation.x += 0.01;
            torusKnot.rotation.y += 0.01;
            renderer.render(scene, camera);
        }}
        animate();
        
        window.addEventListener('resize', () => {{
            camera.aspect = window.innerWidth / window.innerHeight;
            camera.updateProjectionMatrix();
            renderer.setSize(window.innerWidth, window.innerHeight);
        }});
    </script>
</body>
</html>"#,
            prompt=prompt
        );
        html
    }

    /// Generate physics template
    async fn generate_physics_template(&self, prompt: &str) -> String {
        let html = format!(
r#"<!DOCTYPE html>
<html>
<head>
    <meta charset="UTF-8">
    <title>Physics Simulation</title>
    <style>
        body {{ margin: 0; overflow: hidden; background: #1a1a2e; }}
        canvas {{ display: block; }}
    </style>
</head>
<body>
    <canvas id="canvas"></canvas>
    <script>
        // Physics simulation based on prompt: {prompt}
        const canvas = document.getElementById('canvas');
        const ctx = canvas.getContext('2d');
        canvas.width = window.innerWidth;
        canvas.height = window.innerHeight;
        
        class Ball {{
            constructor(x, y, vx, vy, radius, color) {{
                this.x = x;
                this.y = y;
                this.vx = vx;
                this.vy = vy;
                this.radius = radius;
                this.color = color;
                this.mass = radius * radius;
            }}
            
            update() {{
                this.vy += 0.5;
                this.x += this.vx;
                this.y += this.vy;
                
                if (this.y + this.radius > canvas.height) {{
                    this.y = canvas.height - this.radius;
                    this.vy *= -0.8;
                    this.vx *= 0.99;
                }}
                if (this.x - this.radius < 0) {{
                    this.x = this.radius;
                    this.vx *= -0.8;
                }}
                if (this.x + this.radius > canvas.width) {{
                    this.x = canvas.width - this.radius;
                    this.vx *= -0.8;
                }}
            }}
            
            draw() {{
                ctx.beginPath();
                ctx.arc(this.x, this.y, this.radius, 0, Math.PI * 2);
                ctx.fillStyle = this.color;
                ctx.fill();
                ctx.strokeStyle = '#fff';
                ctx.lineWidth = 2;
                ctx.stroke();
            }}
        }}
        
        const balls = [];
        for (let i = 0; i < 20; i++) {{
            const radius = 10 + Math.random() * 20;
            balls.push(new Ball(
                Math.random() * canvas.width,
                Math.random() * canvas.height * 0.5,
                (Math.random() - 0.5) * 10,
                Math.random() * 5,
                radius,
                `hsl(${{Math.random() * 360}}, 70%, 50%)`
            ));
        }}
        
        function animate() {{
            ctx.fillStyle = 'rgba(26, 26, 46, 0.3)';
            ctx.fillRect(0, 0, canvas.width, canvas.height);
            
            balls.forEach(ball => {{
                ball.update();
                ball.draw();
            }});
            
            requestAnimationFrame(animate);
        }}
        animate();
        
        canvas.addEventListener('click', (e) => {{
            const radius = 15 + Math.random() * 25;
            balls.push(new Ball(
                e.clientX, e.clientY,
                (Math.random() - 0.5) * 10,
                -5,
                radius,
                `hsl(${{Math.random() * 360}}, 70%, 50%)`
            ));
        }});
    </script>
</body>
</html>"#,
            prompt=prompt
        );
        html
    }

    /// Generate game template
    async fn generate_game_template(&self, prompt: &str) -> String {
        let html = format!(
r#"<!DOCTYPE html>
<html>
<head>
    <meta charset="UTF-8">
    <title>Simple Game</title>
    <style>
        body {{ margin: 0; overflow: hidden; background: #0f0f23; display: flex; justify-content: center; align-items: center; }}
        canvas {{ border: 2px solid #00ff88; }}
    </style>
</head>
<body>
    <canvas id="gameCanvas" width="800" height="600"></canvas>
    <script>
        // Simple game based on prompt: {prompt}
        const canvas = document.getElementById('gameCanvas');
        const ctx = canvas.getContext('2d');
        
        let player = {{ x: 400, y: 500, width: 50, height: 30, speed: 5 }};
        let bullets = [];
        let enemies = [];
        let score = 0;
        let keys = {{}};
        
        window.addEventListener('keydown', e => keys[e.key] = true);
        window.addEventListener('keyup', e => keys[e.key] = false);
        window.addEventListener('keydown', e => {{
            if (e.key === ' ' && bullets.length < 10) {{
                bullets.push({{ x: player.x + player.width/2 - 2, y: player.y - 10, width: 4, height: 15, speed: 8 }});
            }}
        }});
        
        function spawnEnemy() {{
            enemies.push({{
                x: Math.random() * (canvas.width - 40),
                y: -40,
                width: 40,
                height: 30,
                speed: 2 + Math.random() * 2
            }});
        }}
        
        function update() {{
            if (keys['ArrowLeft'] || keys['a']) player.x -= player.speed;
            if (keys['ArrowRight'] || keys['d']) player.x += player.speed;
            player.x = Math.max(0, Math.min(canvas.width - player.width, player.x));
            
            bullets = bullets.filter(b => {{ b.y -= b.speed; return b.y > -20; }});
            enemies.forEach((e, ei) => {{
                e.y += e.speed;
                bullets.forEach((b, bi) => {{
                    if (b.x < e.x + e.width && b.x + b.width > e.x &&
                        b.y < e.y + e.height && b.y + b.height > e.y) {{
                        bullets.splice(bi, 1);
                        enemies.splice(ei, 1);
                        score += 10;
                    }}
                }});
            }});
            enemies = enemies.filter(e => e.y < canvas.height);
            
            if (Math.random() < 0.02) spawnEnemy();
        }}
        
        function draw() {{
            ctx.fillStyle = '#0f0f23';
            ctx.fillRect(0, 0, canvas.width, canvas.height);
            
            ctx.fillStyle = '#00ff88';
            ctx.fillRect(player.x, player.y, player.width, player.height);
            
            ctx.fillStyle = '#ff0066';
            bullets.forEach(b => ctx.fillRect(b.x, b.y, b.width, b.height));
            
            ctx.fillStyle = '#ffaa00';
            enemies.forEach(e => ctx.fillRect(e.x, e.y, e.width, e.height));
            
            ctx.fillStyle = '#fff';
            ctx.font = '20px monospace';
            ctx.fillText(`Score: ${{score}}`, 10, 30);
        }}
        
        function gameLoop() {{
            update();
            draw();
            requestAnimationFrame(gameLoop);
        }}
        gameLoop();
    </script>
</body>
</html>"#,
            prompt=prompt
        );
        html
    }

    /// Generate animation template
    async fn generate_animation_template(&self, prompt: &str) -> String {
        let html = format!(
r#"<!DOCTYPE html>
<html>
<head>
    <meta charset="UTF-8">
    <title>Creative Animation</title>
    <style>
        body {{ margin: 0; overflow: hidden; background: linear-gradient(135deg, #1a1a2e, #16213e); }}
        canvas {{ display: block; }}
    </style>
</head>
<body>
    <canvas id="animCanvas"></canvas>
    <script>
        // Animation based on prompt: {prompt}
        const canvas = document.getElementById('animCanvas');
        const ctx = canvas.getContext('2d');
        canvas.width = window.innerWidth;
        canvas.height = window.innerHeight;
        
        let time = 0;
        const particles = [];
        
        for (let i = 0; i < 100; i++) {{
            particles.push({{
                x: Math.random() * canvas.width,
                y: Math.random() * canvas.height,
                vx: (Math.random() - 0.5) * 2,
                vy: (Math.random() - 0.5) * 2,
                size: Math.random() * 5 + 1,
                hue: Math.random() * 60 + 180
            }});
        }}
        
        function draw() {{
            ctx.fillStyle = 'rgba(26, 26, 46, 0.1)';
            ctx.fillRect(0, 0, canvas.width, canvas.height);
            
            particles.forEach(p => {{
                p.x += p.vx + Math.sin(time * 0.01 + p.x * 0.01) * 0.5;
                p.y += p.vy + Math.cos(time * 0.01 + p.y * 0.01) * 0.5;
                
                if (p.x < 0 || p.x > canvas.width) p.vx *= -1;
                if (p.y < 0 || p.y > canvas.height) p.vy *= -1;
                
                ctx.beginPath();
                ctx.arc(p.x, p.y, p.size, 0, Math.PI * 2);
                ctx.fillStyle = `hsl(${{p.hue}}, 70%, 60%)`;
                ctx.fill();
            }});
            
            particles.forEach((p1, i) => {{
                particles.slice(i + 1).forEach(p2 => {{
                    const dx = p1.x - p2.x;
                    const dy = p1.y - p2.y;
                    const dist = Math.sqrt(dx*dx + dy*dy);
                    if (dist < 100) {{
                        ctx.beginPath();
                        ctx.strokeStyle = `rgba(100, 200, 255, ${{1 - dist/100}})`;
                        ctx.lineWidth = 1;
                        ctx.moveTo(p1.x, p1.y);
                        ctx.lineTo(p2.x, p2.y);
                        ctx.stroke();
                    }}
                }});
            }});
            
            time++;
            requestAnimationFrame(draw);
        }}
        draw();
    </script>
</body>
</html>"#,
            prompt=prompt
        );
        html
    }

    /// Generate general template
    async fn generate_general_template(&self, prompt: &str) -> String {
        let html = format!(
r#"<!DOCTYPE html>
<html>
<head>
    <meta charset="UTF-8">
    <title>Creative Code</title>
    <style>
        body {{
            margin: 0;
            padding: 40px;
            background: linear-gradient(135deg, #667eea 0%, #764ba2 100%);
            min-height: 100vh;
            font-family: 'Segoe UI', Tahoma, Geneva, Verdana, sans-serif;
            color: white;
        }}
        .container {{
            max-width: 800px;
            margin: 0 auto;
            text-align: center;
        }}
        h1 {{ font-size: 3em; margin-bottom: 20px; text-shadow: 2px 2px 4px rgba(0,0,0,0.3); }}
        .card {{
            background: rgba(255,255,255,0.1);
            padding: 30px;
            border-radius: 20px;
            backdrop-filter: blur(10px);
            box-shadow: 0 8px 32px rgba(0,0,0,0.1);
        }}
        .prompt {{ font-size: 1.2em; margin-bottom: 30px; opacity: 0.9; }}
        .buttons {{ display: flex; gap: 15px; justify-content: center; flex-wrap: wrap; }}
        button {{
            padding: 15px 30px;
            font-size: 1em;
            border: none;
            border-radius: 30px;
            background: linear-gradient(135deg, #f093fb 0%, #f5576c 100%);
            color: white;
            cursor: pointer;
            transition: transform 0.2s, box-shadow 0.2s;
        }}
        button:hover {{ transform: translateY(-3px); box-shadow: 0 5px 20px rgba(0,0,0,0.2); }}
    </style>
</head>
<body>
    <div class="container">
        <h1>✨ Creative Code Generator</h1>
        <div class="card">
            <p class="prompt">Prompt: {prompt}</p>
            <div class="buttons">
                <button onclick="alert('Let\'s create something amazing!')">Get Started</button>
                <button onclick="document.body.style.background = document.body.style.background === 'linear-gradient(135deg, #667eea 0%, #764ba2 100%)' ? 'linear-gradient(135deg, #f093fb 0%, #f5576c 100%)' : 'linear-gradient(135deg, #667eea 0%, #764ba2 100%)'">Change Theme</button>
                <button onclick="document.body.style.transform = 'rotate(' + Math.random()*10 + 'deg)'">Random Rotate</button>
            </div>
        </div>
    </div>
</body>
</html>"#,
            prompt=prompt
        );
        html
    }

    /// Get model status report (if available)
    pub fn get_status_report(&self) -> Option<String> {
        self.model_manager.as_ref().map(|mm| {
            let report = mm.get_status_report();
            serde_json::to_string_pretty(&report).unwrap_or_default()
        })
    }
}

impl Default for CreativeCodeGenerator {
    fn default() -> Self {
        Self::new()
    }
}
