"""Stage the pinned Linux x86-64 Form verifier and its trusted imports."""

from hashlib import sha256
import os
from pathlib import Path
import platform
from urllib.request import urlopen


REVISION = "568c2b419f5b4d4ac9c1ebd77636dff1537280f6"
BINARY_SHA256 = "9c07c5043752720f9b0e9b2891eb361c7193b0f51a8aa74023a5f54ec0279554"
_BASE = f"https://raw.githubusercontent.com/1jehuang/form-lang/{REVISION}"
# Repository path -> (byte count, SHA-256). Bound reads even for untrusted inputs.
_FILES = {
    "form": (5_768_136, BINARY_SHA256),
    "FormLang/BinNatLeaf.form": (25879, "863d113526aba3906f5299c62737de0376e64593d0c616ffa12ab2bfdd9c4a5c"),
    "FormLang/Equality.form": (1348, "a508660a8c85bddd10398a1c8dab5a1665bf5c48807d687dc342bcbc7f1b9114"),
    "FormLang/Lease.form": (5254, "e8eed477bc18ba0b3b0d804b59dbb12e137c68fac70cb1799e2fa5ce68ef857a"),
    "FormLang/NatDivMod.form": (1790, "e1920b359ffdf5c73bdaf63c3fb7354f60604ab6040e81f41e32b245b3ebef46"),
    "FormLang/NatLin.form": (25245, "f3db5b5dd901b4d9c2725b2946f1aced2fc58ea386575ee2fead2833b6c33e8a"),
    "FormLang/Native.form": (5065, "0d303256da5a9f945beb40e15256ab032b06f0613b681da04df4ad10c855e900"),
    "FormLang/PListLeaf.form": (790, "b64f4a1062d11cbb77fa220de92043861333414344ac09edc7a045af373c9ac5"),
    "FormLang/TsoBase.form": (5095, "ff47ed6a7deb416af753c1c9231a33582b7db943c265718d242b57a3cdc3c96e"),
    "FormLang/TsoLogic.form": (2920, "0a328764f8633878f0905492d12108dd05a87dc735ead5a1bbe455db9f7e2211"),
}


def stage(directory: Path) -> Path:
    """Populate an empty private directory. FORM_LANG_DIR forces offline mode."""
    if platform.system() != "Linux" or platform.machine() != "x86_64":
        raise RuntimeError("The pinned Form verifier requires Linux x86-64")
    if directory.is_symlink() or any(directory.iterdir()):
        raise RuntimeError("Form staging needs an empty private directory")
    root = os.environ.get("FORM_LANG_DIR")
    if root == "":
        raise RuntimeError("FORM_LANG_DIR is set but empty")

    # Check the entire set before writing anything. Never reopen a checked input.
    verified = {}
    for name, (size, digest) in _FILES.items():
        source = (Path(root) / name).open("rb") if root is not None else urlopen(
            f"{_BASE}/{name}", timeout=30
        )
        with source:
            data = source.read(size + 1)
        if len(data) != size or sha256(data).hexdigest() != digest:
            raise RuntimeError(f"Form pin mismatch for {name} at {REVISION}")
        verified[directory / Path(name).name] = data

    for path, data in verified.items():
        with path.open("xb") as output:
            output.write(data)
    binary = directory / "form"
    binary.chmod(0o700)
    return binary
