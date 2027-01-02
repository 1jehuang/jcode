#!/usr/bin/env bash
# Build the private, headless renderer, not an installable terminal. No root, display or Go required.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
base=d471f2968e7828dcfec15e021d44ae0b1ca8e733
out=${1:-${XDG_CACHE_HOME:-$HOME/.cache}/jcode/kitty-render}
if [[ -e $out ]]; then
  echo "Choose a new build directory, $out already exists" >&2
  exit 1
fi
mkdir -p "$out"
cd "$out"
if [[ -n ${KITTY_SOURCE:-} ]]; then
  git -C "$KITTY_SOURCE" archive "$base" | tar -x
else
  git init -q
  git fetch --depth=1 https://github.com/kovidgoyal/kitty.git "$base"
  git checkout -q --detach "$base"
fi
git apply "$here/kitty.patch"
cp "$here/headless.c" kitty/headless.c
if [[ -n ${KITTY_SYMBOLS_FONT:-} ]]; then
  mkdir -p fonts
  cp "$KITTY_SYMBOLS_FONT" fonts/SymbolsNerdFontMono-Regular.ttf
fi
flags=()
if [[ -n ${KITTY_DEPS:-} ]]; then
  export PATH="$KITTY_DEPS/slang/bin:$PATH"
  flags+=(-I "$KITTY_DEPS/simde")
fi
python3 setup.py build --vcs-rev "$base" --skip-building-kitten --disable-link-time-optimization --ignore-compiler-warnings "${flags[@]}"
# Require the new extension and its shaders, not a system-installed kitty.
LIBGL_ALWAYS_SOFTWARE=1 python3 - <<'PY'
from pathlib import Path
from kitty.config import load_config
from kitty.fast_data_types import headless_cell_size, render_screen_headless, Screen, set_options
from kitty.fonts.render import set_font_family
from kitty.main import load_all_shaders

options = load_config()
set_options(options, True, False, False)
set_font_family(options, add_builtin_nerd_font=True, threaded=False)
w, h = headless_cell_size(192)
screen = Screen(None, 2, 10, 0, w, h)
screen.draw('jcode')
pixels, width, height = render_screen_headless(str(Path('kitty/opengl.so').resolve()), screen, load_all_shaders, 10, 2)
assert (width, height) == (10*w, 2*h) and len(set(pixels)) > 4, 'bad headless frame'
print('Kitty EGL renderer ready:', Path.cwd())
PY
