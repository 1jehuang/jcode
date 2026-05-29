# MCP Server for Open-AutoGLM
# Provides: Web browser automation, Mobile app control, Auto-testing & regression
# Version: 1.0
#
# Prerequisites:
#   1. pip install -r requirements.txt
#   2. playwright install chromium  (for web automation)
#   3. Set env vars (see README.md)
#
# Integration:
#   CarpAI auto-connects when configured in config/mcp_servers.yaml

from mcp.server import FastMCP
import os
import json
import base64
import logging
from datetime import datetime
from typing import Optional

# Configure logging
logging.basicConfig(level=logging.INFO)
logger = logging.getLogger(__name__)

# =============================================================================
# Create MCP server
# =============================================================================
mcp = FastMCP("open_autoglm")

# =============================================================================
# Configuration from environment
# =============================================================================
AUTOGLM_API_KEY = os.getenv("AUTOGLM_API_KEY", "")
AUTOGLM_BASE_URL = os.getenv("AUTOGLM_BASE_URL", "https://open.bigmodel.cn/api/paas/v4")
AUTOGLM_MODEL = os.getenv("AUTOGLM_MODEL", "autoglm-phone")
AUTOGLM_MAX_STEPS = int(os.getenv("AUTOGLM_MAX_STEPS", "30"))
USE_PLAYWRIGHT = os.getenv("AUTOGLM_USE_PLAYWRIGHT", "true").lower() == "true"
SCREENSHOT_DIR = os.getenv("AUTOGLM_SCREENSHOT_DIR", os.path.expanduser("~/.carpai/screenshots"))
REGRESSION_BASELINE_DIR = os.getenv("AUTOGLM_BASELINE_DIR", os.path.expanduser("~/.carpai/regression_baseline"))

os.makedirs(SCREENSHOT_DIR, exist_ok=True)
os.makedirs(REGRESSION_BASELINE_DIR, exist_ok=True)

# =============================================================================
# Lazy-loaded modules (to avoid import errors if optional deps missing)
# =============================================================================

def _get_playwright():
    """Lazy import playwright — only load when web tools are used."""
    try:
        from playwright.sync_api import sync_playwright
        return sync_playwright
    except ImportError:
        raise ImportError(
            "playwright not installed. Run: pip install playwright && playwright install chromium"
        )

def _get_pil():
    """Lazy import PIL — only load when image comparison is needed."""
    try:
        from PIL import Image, ImageChops, ImageDraw
        return Image, ImageChops, ImageDraw
    except ImportError:
        raise ImportError(
            "Pillow not installed. Run: pip install Pillow"
        )

# Global browser state (single browser instance across MCP calls)
_browser = None
_page = None

def _ensure_browser():
    """Get or create the shared browser instance."""
    global _browser, _page
    if _page is None:
        pw = _get_playwright()
        _browser = pw().__enter__().chromium.launch(headless=True)
        _page = _browser.new_page()
        logger.info("Browser launched")
    return _page

def _close_browser():
    """Close the shared browser instance."""
    global _browser, _page
    if _browser:
        _browser.close()
        _browser = None
        _page = None
        logger.info("Browser closed")

def _save_screenshot(page, name: str) -> str:
    """Save screenshot and return path."""
    timestamp = datetime.now().strftime("%Y%m%d_%H%M%S_%f")
    filename = f"{name}_{timestamp}.png"
    filepath = os.path.join(SCREENSHOT_DIR, filename)
    page.screenshot(path=filepath, full_page=True)
    logger.info(f"Screenshot saved: {filepath}")
    return filepath

# =============================================================================
# Web Browser Tools
# =============================================================================

@mcp.tool()
async def browser_navigate(url: str) -> str:
    """Navigate browser to a specific URL."""
    try:
        page = _ensure_browser()
        page.goto(url, wait_until="networkidle")
        return f"Navigated to {url}. Title: {page.title()}"
    except Exception as e:
        return f"Error navigating to {url}: {str(e)}"

@mcp.tool()
async def browser_click(selector: str = "", text: str = "") -> str:
    """Click an element on the page by CSS selector or visible text.

    Args:
        selector: CSS selector (e.g. '#login-btn', '.submit-button', 'button[type="submit"]')
        text: Visible text of the element to click (alternative to selector)
    """
    try:
        page = _ensure_browser()
        if text:
            element = page.get_by_text(text, exact=True)
            element.click()
            return f"Clicked element with text: '{text}'"
        elif selector:
            page.click(selector)
            return f"Clicked element: {selector}"
        else:
            return "Error: provide either 'selector' or 'text'"
    except Exception as e:
        return f"Error clicking: {str(e)}"

@mcp.tool()
async def browser_type(selector: str, text: str, clear_first: bool = True) -> str:
    """Type text into an input field.

    Args:
        selector: CSS selector for the input field
        text: Text to type
        clear_first: Clear the field before typing (default: True)
    """
    try:
        page = _ensure_browser()
        element = page.locator(selector)
        if clear_first:
            element.fill("")
        element.type(text, delay=10)
        return f"Typed '{text[:50]}{'...' if len(text)>50 else ''}' into {selector}"
    except Exception as e:
        return f"Error typing: {str(e)}"

@mcp.tool()
async def browser_screenshot(description: str = "", full_page: bool = True) -> str:
    """Capture a screenshot of the current page.

    Args:
        description: Label for the screenshot (used in filename)
        full_page: Capture full page or viewport only
    """
    try:
        page = _ensure_browser()
        name = description.replace(" ", "_") if description else "page"
        timestamp = datetime.now().strftime("%Y%m%d_%H%M%S_%f")
        filename = f"browser_{name}_{timestamp}.png"
        filepath = os.path.join(SCREENSHOT_DIR, filename)
        page.screenshot(path=filepath, full_page=full_page)
        with open(filepath, "rb") as f:
            b64 = base64.b64encode(f.read()).decode()
        result = {
            "path": filepath,
            "size_bytes": os.path.getsize(filepath),
            "image_base64": b64,
            "url": page.url,
            "title": page.title(),
        }
        return json.dumps(result, ensure_ascii=False)
    except Exception as e:
        return json.dumps({"error": str(e)})

@mcp.tool()
async def browser_extract(selector: str = "") -> str:
    """Extract text content from the page.

    Args:
        selector: CSS selector to extract from (empty = entire page text)
    """
    try:
        page = _ensure_browser()
        if selector:
            elements = page.locator(selector).all()
            texts = [el.inner_text() for el in elements]
            return json.dumps({"count": len(texts), "items": texts}, ensure_ascii=False)
        else:
            return page.content()
    except Exception as e:
        return json.dumps({"error": str(e)})

@mcp.tool()
async def browser_info() -> str:
    """Get current browser page info (URL, title, cookies, etc.)"""
    try:
        page = _ensure_browser()
        info = {
            "url": page.url,
            "title": page.title(),
            "viewport": {"width": page.viewport_size["width"], "height": page.viewport_size["height"]},
        }
        return json.dumps(info, ensure_ascii=False)
    except Exception as e:
        return json.dumps({"error": str(e)})

@mcp.tool()
async def browser_close() -> str:
    """Close the current browser session."""
    try:
        _close_browser()
        return "Browser closed"
    except Exception as e:
        return f"Error closing browser: {str(e)}"

# =============================================================================
# Mobile App Tools (via ADB)
# =============================================================================

@mcp.tool()
async def app_launch(package: str, activity: str = "") -> str:
    """Launch an Android app via ADB.

    Args:
        package: Android package name (e.g. 'com.android.settings')
        activity: Activity to launch (optional, uses default launcher if empty)
    """
    try:
        import subprocess
        if activity:
            cmd = f"adb shell am start -n {package}/{activity}"
        else:
            cmd = f"adb shell monkey -p {package} 1"
        result = subprocess.run(cmd, shell=True, capture_output=True, text=True, timeout=15)
        stdout = result.stdout.strip()[:200]
        stderr = result.stderr.strip()[:200]
        return f"Launch result: {stdout}" + (f" (stderr: {stderr})" if stderr else "")
    except subprocess.TimeoutExpired:
        return "Error: ADB command timed out"
    except FileNotFoundError:
        return "Error: adb not found in PATH. Install Android SDK platform-tools."
    except Exception as e:
        return f"Error launching app: {str(e)}"

@mcp.tool()
async def app_tap(x: int, y: int, description: str = "") -> str:
    """Tap at specified coordinates on the device screen.

    Args:
        x: X coordinate
        y: Y coordinate
        description: What this tap does (for logging)
    """
    try:
        import subprocess
        cmd = f"adb shell input tap {x} {y}"
        subprocess.run(cmd, shell=True, capture_output=True, timeout=10)
        desc = f" ({description})" if description else ""
        return f"Tapped ({x}, {y}){desc}"
    except Exception as e:
        return f"Error tapping: {str(e)}"

@mcp.tool()
async def app_type(text: str) -> str:
    """Type text into the currently focused field on the device.

    Args:
        text: Text to type
    """
    try:
        import subprocess
        escaped = text.replace(" ", "%s").replace("'", "")
        cmd = f"adb shell input text '{escaped}'"
        subprocess.run(cmd, shell=True, capture_output=True, timeout=10)
        return f"Typed: '{text[:50]}{'...' if len(text)>50 else ''}'"
    except Exception as e:
        return f"Error typing: {str(e)}"

@mcp.tool()
async def app_swipe(x1: int, y1: int, x2: int, y2: int, duration_ms: int = 300) -> str:
    """Swipe on the device screen.

    Args:
        x1: Start X
        y1: Start Y
        x2: End X
        y2: End Y
        duration_ms: Swipe duration in milliseconds
    """
    try:
        import subprocess
        cmd = f"adb shell input swipe {x1} {y1} {x2} {y2} {duration_ms}"
        subprocess.run(cmd, shell=True, capture_output=True, timeout=10)
        return f"Swiped ({x1},{y1}) -> ({x2},{y2})"
    except Exception as e:
        return f"Error swiping: {str(e)}"

@mcp.tool()
async def app_back() -> str:
    """Press the back button on the device."""
    try:
        import subprocess
        subprocess.run("adb shell input keyevent KEYCODE_BACK", shell=True, capture_output=True, timeout=5)
        return "Back button pressed"
    except Exception as e:
        return f"Error: {str(e)}"

@mcp.tool()
async def screen_snapshot(description: str = "") -> str:
    """Capture a screenshot from the connected device via ADB.

    Args:
        description: Label for the screenshot
    """
    try:
        import subprocess
        name = description.replace(" ", "_") if description else "device"
        timestamp = datetime.now().strftime("%Y%m%d_%H%M%S_%f")
        filename = f"device_{name}_{timestamp}.png"
        filepath = os.path.join(SCREENSHOT_DIR, filename)

        subprocess.run("adb shell screencap -p /sdcard/screen.png", shell=True, capture_output=True, timeout=10)
        subprocess.run(f"adb pull /sdcard/screen.png {filepath}", shell=True, capture_output=True, timeout=10)

        with open(filepath, "rb") as f:
            b64 = base64.b64encode(f.read()).decode()
        return json.dumps({
            "path": filepath,
            "size_bytes": os.path.getsize(filepath),
            "image_base64": b64,
        }, ensure_ascii=False)
    except FileNotFoundError:
        return json.dumps({"error": "adb not found in PATH"})
    except Exception as e:
        return json.dumps({"error": str(e)})

# =============================================================================
# Smart Automation Tools
# =============================================================================

@mcp.tool()
async def auto_plan(instruction: str, platform: str = "web") -> str:
    """Execute a natural-language task automatically.

    Uses Playwright (web) or ADB (mobile) to understand the current screen,
    plan actions via AutoGLM vision model, and execute them step by step.

    Args:
        instruction: Natural language description of what to do
        platform: Target platform: 'web' | 'android' | 'harmonyos' | 'ios'
    """
    if not AUTOGLM_API_KEY:
        return json.dumps({
            "error": "AUTOGLM_API_KEY not set. "
                     "Without it, only basic browser tools are available. "
                     "Set the env var or use individual browser_* / app_* tools instead."
        })

    # Option A: Use AutoGLM vision model for smart planning
    try:
        import httpx
        from httpx import AsyncClient

        # Take initial screenshot
        screenshot_data = ""
        if platform == "web":
            page = _ensure_browser()
            screenshot_path = _save_screenshot(page, "autoglm_preview")
            with open(screenshot_path, "rb") as f:
                screenshot_data = base64.b64encode(f.read()).decode()
        else:
            import subprocess
            subprocess.run("adb shell screencap -p /sdcard/screen.png", shell=True, capture_output=True, timeout=10)
            subprocess.run(f"adb pull /sdcard/screen.png {os.path.join(SCREENSHOT_DIR, 'autoglm_preview.png')}", shell=True, capture_output=True, timeout=10)
            with open(os.path.join(SCREENSHOT_DIR, 'autoglm_preview.png'), "rb") as f:
                screenshot_data = base64.b64encode(f.read()).decode()

        async with AsyncClient(timeout=120.0) as client:
            resp = await client.post(
                f"{AUTOGLM_BASE_URL}/chat/completions",
                headers={
                    "Authorization": f"Bearer {AUTOGLM_API_KEY}",
                    "Content-Type": "application/json",
                },
                json={
                    "model": AUTOGLM_MODEL,
                    "messages": [{
                        "role": "user",
                        "content": [
                            {"type": "text", "text": instruction},
                            {"type": "image_url", "image_url": {"url": f"data:image/png;base64,{screenshot_data}"}},
                        ]
                    }],
                    "max_tokens": 4096,
                }
            )
            result = resp.json()
            return json.dumps(result, ensure_ascii=False)

    except ImportError:
        return json.dumps({
            "error": "httpx not installed. Run: pip install httpx",
            "fallback": "Use individual browser_* / app_* tools directly"
        })
    except Exception as e:
        return json.dumps({"error": str(e)})

# =============================================================================
# Regression Testing Tools
# =============================================================================

@mcp.tool()
async def regression_run(
    test_suite: str,
    baseline_screenshots_dir: str = "",
    diff_threshold: float = 5.0,
) -> str:
    """Run a regression test suite: execute steps, screenshot, compare with baseline.

    The test_suite is a JSON string defining test steps:
    ```json
    [
        {"action": "navigate", "url": "https://example.com/login", "screenshot_after": true},
        {"action": "type", "selector": "#username", "text": "admin"},
        {"action": "type", "selector": "#password", "text": "password"},
        {"action": "click", "selector": "#login-btn", "screenshot_after": true},
        {"action": "screenshot", "description": "dashboard_after_login"}
    ]
    ```

    Args:
        test_suite: JSON string of test steps or path to .json test file
        baseline_screenshots_dir: Directory with baseline screenshots for comparison
        diff_threshold: Max allowed pixel difference percentage (default: 5.0)
    """
    try:
        Image, ImageChops, ImageDraw = _get_pil()
    except ImportError:
        return json.dumps({"error": "Pillow not installed. Run: pip install Pillow"})

    # Load test suite
    try:
        if os.path.isfile(test_suite):
            with open(test_suite) as f:
                steps = json.load(f)
        else:
            steps = json.loads(test_suite)
    except (json.JSONDecodeError, FileNotFoundError) as e:
        return json.dumps({"error": f"Invalid test suite: {e}"})

    if not isinstance(steps, list):
        return json.dumps({"error": "Test suite must be a JSON array of steps"})

    # Determine baseline directory
    baseline_dir = baseline_screenshots_dir if baseline_screenshots_dir else REGRESSION_BASELINE_DIR
    results_dir = os.path.join(SCREENSHOT_DIR, f"regression_{datetime.now().strftime('%Y%m%d_%H%M%S')}")
    os.makedirs(results_dir, exist_ok=True)

    results = []
    all_pass = True

    for i, step in enumerate(steps):
        action = step.get("action", "")
        step_name = step.get("description", f"step_{i+1}")
        result = {"step": i+1, "name": step_name, "action": action, "pass": False}

        try:
            # Execute action
            if action == "navigate":
                result["output"] = await browser_navigate(step["url"])
                result["pass"] = True

            elif action == "click":
                result["output"] = await browser_click(selector=step.get("selector",""), text=step.get("text",""))
                result["pass"] = True

            elif action == "type":
                result["output"] = await browser_type(step["selector"], step["text"])
                result["pass"] = True

            elif action == "screenshot" or step.get("screenshot_after"):
                page = _ensure_browser()
                screenshot_path = _save_screenshot(page, step_name)

                # Compare with baseline
                baseline_path = os.path.join(baseline_dir, f"{step_name}.png")
                if os.path.exists(baseline_path):
                    diff_path = os.path.join(results_dir, f"diff_{step_name}.png")
                    with Image.open(baseline_path).convert("RGB") as base_img:
                        with Image.open(screenshot_path).convert("RGB") as new_img:
                            diff = ImageChops.difference(base_img, new_img)
                            import numpy as np
                            diff_pct = float(np.array(diff).mean())

                            if diff_pct > diff_threshold:
                                # Highlight differences
                                mask = np.array(diff) > 30
                                highlight = base_img.copy()
                                draw = ImageDraw.Draw(highlight)
                                for y in range(mask.shape[0]):
                                    for x in range(mask.shape[1]):
                                        if mask[y, x].any():
                                            draw.rectangle([x-2, y-2, x+2, y+2], outline="red", width=1)
                                highlight.save(diff_path)

                                result["pass"] = False
                                result["diff_pct"] = round(diff_pct, 2)
                                result["diff_image"] = diff_path
                                result["message"] = f"Visual difference detected: {diff_pct:.1f}%"
                                all_pass = False
                            else:
                                result["pass"] = True
                                result["diff_pct"] = round(diff_pct, 2)
                                result["message"] = f"Visual match (diff: {diff_pct:.1f}%)"
                else:
                    # First run: save as baseline
                    os.makedirs(baseline_dir, exist_ok=True)
                    import shutil
                    shutil.copy(screenshot_path, os.path.join(baseline_dir, f"{step_name}.png"))
                    result["pass"] = True
                    result["message"] = "Baseline created (no previous screenshot)"
                    result["baseline_path"] = os.path.join(baseline_dir, f"{step_name}.png")

            elif action == "wait":
                import asyncio
                await asyncio.sleep(step.get("seconds", 1))
                result["pass"] = True

            elif action == "assert_text":
                page = _ensure_browser()
                expected = step["text"]
                body_text = page.inner_text("body")
                if expected in body_text:
                    result["pass"] = True
                    result["message"] = f"Text found: '{expected[:50]}'"
                else:
                    result["pass"] = False
                    result["message"] = f"Text not found: '{expected[:50]}'"
                    all_pass = False

            else:
                result["pass"] = False
                result["message"] = f"Unknown action: {action}"

        except Exception as e:
            result["pass"] = False
            result["error"] = str(e)
            result["message"] = f"Exception: {str(e)}"
            all_pass = False

        results.append(result)

    # Save report
    report = {
        "test_suite": test_suite if len(test_suite) < 100 else test_suite[:100] + "...",
        "timestamp": datetime.now().isoformat(),
        "total_steps": len(steps),
        "passed_steps": sum(1 for r in results if r["pass"]),
        "failed_steps": sum(1 for r in results if not r["pass"]),
        "all_pass": all_pass,
        "results_dir": results_dir,
        "steps": results,
    }
    report_path = os.path.join(results_dir, "report.json")
    with open(report_path, "w") as f:
        json.dump(report, f, indent=2, ensure_ascii=False)

    return json.dumps(report, indent=2, ensure_ascii=False)

# =============================================================================
# Utility Tools
# =============================================================================

@mcp.tool()
async def get_screenshot_dir() -> str:
    """Get the screenshots directory path."""
    return SCREENSHOT_DIR

@mcp.tool()
async def health() -> str:
    """Check if the MCP server and its dependencies are working."""
    checks = {
        "playwright": False,
        "pillow": False,
        "adb": False,
        "autoglm_api": False,
    }
    # Check Playwright
    try:
        _get_playwright()
        checks["playwright"] = True
    except ImportError:
        pass
    # Check Pillow
    try:
        _get_pil()
        checks["pillow"] = True
    except ImportError:
        pass
    # Check ADB
    try:
        import subprocess
        subprocess.run("adb --version", shell=True, capture_output=True, timeout=5)
        checks["adb"] = True
    except Exception:
        pass
    # Check AutoGLM API key
    checks["autoglm_api"] = bool(AUTOGLM_API_KEY)

    return json.dumps({
        "status": "running",
        "screenshot_dir": SCREENSHOT_DIR,
        "dependencies": checks,
    }, indent=2)

# =============================================================================
# Main entry point
# =============================================================================

if __name__ == "__main__":
    logger.info("Starting Open-AutoGLM MCP Server...")
    logger.info(f"Screenshot directory: {SCREENSHOT_DIR}")
    logger.info(f"Playwright available: {USE_PLAYWRIGHT}")
    logger.info(f"AutoGLM API configured: {bool(AUTOGLM_API_KEY)}")
    mcp.run()
