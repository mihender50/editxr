#!/usr/bin/env python3
"""Example 08: Config migration, readonly/line CLI, workspace trust, themes/NO_COLOR, byte credits, offline AI image consent, and Integration Doctor.

Demonstrates:
  - F-030: Integration Doctor overlay (``F1``)
  - F-032: CLI flags ``--readonly`` and ``--line N``
  - F-041 / F-042 / F-051: ``config.toml`` loading and ``migrate-config``
  - F-045 / F-049: Workspace trust prompt for untrusted ``.editxr/config.toml``
  - F-053: Runtime byte-credit ceiling rejection (``EDITXR_BYTE_CREDIT_LIMITS`` -> exit 2)
  - F-058: Theme selection (``high_contrast``) and strict ``NO_COLOR=1`` compliance
  - F-059: Offline AI image generation consent preview (``EDITXR_IMAGE_FIXTURE``)
"""

from __future__ import annotations

from pathlib import Path
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from _harness import (  # noqa: E402
    PtyEditor,
    has_colour_sgr,
    isolated_env,
    make_png_1x1,
    run_example_main,
    temp_workspace,
)

FIXTURE_DIR = Path(__file__).resolve().parent


def run(binary: Path) -> str:
    with temp_workspace("exr-08-") as root:
        work = root / "work"
        env = isolated_env(root)

        # 1. Config migration: 0.9 -> 1.0 succeeds; incompatible 2.0 is refused without creating output.
        legacy_in = work / "legacy-config.toml"
        legacy_in.write_bytes((FIXTURE_DIR / "legacy-config.toml").read_bytes())
        migrated_out = work / "migrated-config.toml"
        ok_mig = subprocess.run(
            [str(binary), "migrate-config", "--from-version", "0.9", str(legacy_in), str(migrated_out)],
            env=env,
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )
        if ok_mig.returncode != 0 or not migrated_out.is_file():
            raise AssertionError(f"migrate-config 0.9 failed: rc={ok_mig.returncode} err={ok_mig.stderr!r}")

        bad_out = work / "should-not-exist.toml"
        bad_mig = subprocess.run(
            [str(binary), "migrate-config", "--from-version", "2.0", str(legacy_in), str(bad_out)],
            env=env,
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )
        if bad_mig.returncode == 0 or bad_out.exists():
            raise AssertionError("migrate-config unexpectedly accepted schema version 2.0")

        # 2. Byte-credit ceiling refusal: oversized EDITXR_BYTE_CREDIT_LIMITS exits 2 without modifying file.
        doc = work / "doc.md"
        doc_bytes = b"line one\nline two\nline three target\nline four\n"
        doc.write_bytes(doc_bytes)
        credit_env = isolated_env(root, {"EDITXR_BYTE_CREDIT_LIMITS": "effect=999999999"})
        credit_proc = subprocess.run(
            [str(binary), "open", str(doc)],
            env=credit_env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )
        if credit_proc.returncode != 2 or doc.read_bytes() != doc_bytes:
            raise AssertionError(
                f"expected exit 2 on oversized byte-credit cap, got rc={credit_proc.returncode} err={credit_proc.stderr!r}"
            )

        # 3. --readonly --line 3 opens on line 3, blocks edits, and leaves file intact.
        with PtyEditor([str(binary), "open", str(doc), "--readonly", "--line", "3"], env=env) as editor:
            if not editor.wait_for("Ln 3, Col 1"):
                raise AssertionError(f"--line 3 did not land on Ln 3, Col 1:\n{editor.screen_text()}")
            editor.send(b"BLOCKED")
            editor.send_key("ctrl+s")
            if doc.read_bytes() != doc_bytes:
                raise AssertionError("--readonly mode allowed writing to disk!")
            rc = editor.quit_clean()
            if rc != 0:
                raise AssertionError(f"expected exit 0 from --readonly session, got {rc}")

        # 4. Themes + strict NO_COLOR=1 compliance.
        cfg_dir = Path(env["XDG_CONFIG_HOME"]) / "editxr"
        cfg_dir.mkdir(parents=True, exist_ok=True)
        (cfg_dir / "config.toml").write_bytes((FIXTURE_DIR / "config.toml").read_bytes())

        with PtyEditor([str(binary), "open", str(doc)], env=env) as colored:
            if not (colored.wait_for("line three target") and colored.wait_for("Ln 1, Col 1")):
                raise AssertionError("high_contrast session did not render")
            if not has_colour_sgr(bytes(colored.raw)):
                raise AssertionError("expected ANSI colour SGR in normal colour session")
            if colored.quit_clean() != 0:
                raise AssertionError("colour session did not exit 0")

        no_color_env = isolated_env(root, {"NO_COLOR": "1"})
        with PtyEditor([str(binary), "open", str(doc)], env=no_color_env) as mono:
            if not (mono.wait_for("line three target") and mono.wait_for("Ln 1, Col 1")):
                raise AssertionError("NO_COLOR=1 session did not render")
            if has_colour_sgr(bytes(mono.raw)):
                raise AssertionError("NO_COLOR=1 session emitted colour SGR escape sequence!")
            if mono.quit_clean() != 0:
                raise AssertionError("NO_COLOR=1 session did not exit 0")

        # 5. Untrusted workspace .editxr/config.toml opens the workspace trust prompt; Esc stays Restricted.
        untrusted_ws = work / "untrusted"
        (untrusted_ws / ".editxr").mkdir(parents=True)
        (untrusted_ws / ".editxr" / "config.toml").write_text('theme = "light"\n', encoding="utf-8")
        untrusted_doc = untrusted_ws / "notes.md"
        untrusted_doc.write_text("# Untrusted Workspace\n\nBody.\n", encoding="utf-8")
        with PtyEditor([str(binary), "open", str(untrusted_doc)], env=env, cwd=untrusted_ws) as editor:
            if not editor.wait_until(
                lambda: "Trust" in editor.screen_text() or "Restricted" in editor.screen_text()
            ):
                raise AssertionError(f"workspace trust prompt did not appear:\n{editor.screen_text()}")
            editor.send_key("esc")
            if not editor.wait_for("Untrusted Workspace"):
                raise AssertionError(f"document did not render after declining trust:\n{editor.screen_text()}")
            if editor.quit_clean() != 0:
                raise AssertionError("untrusted workspace session did not exit 0")

        # 6. Offline AI image consent (EDITXR_IMAGE_FIXTURE) + F1 Integration Doctor.
        img_dir = work / "imgdemo"
        img_dir.mkdir()
        img_doc = img_dir / "post.md"
        orig_img_doc = "# Visual Post\n\nIntro line.\n"
        img_doc.write_text(orig_img_doc, encoding="utf-8")
        fixture_png = work / "fixture.png"
        fixture_png.write_bytes(make_png_1x1())

        img_env = isolated_env(root, {"EDITXR_IMAGE_FIXTURE": str(fixture_png)})
        with PtyEditor([str(binary), "open", str(img_doc)], env=img_env, cols=160, cwd=img_dir) as editor:
            if not (editor.wait_for("Visual Post") and editor.wait_for("| r0")):
                raise AssertionError("imgdemo post.md did not open")

            # F1 opens Integration Doctor overlay.
            editor.send_key("f1")
            if not editor.wait_for("EditXR Integration Doctor"):
                raise AssertionError(f"F1 did not open EditXR Integration Doctor:\n{editor.screen_text()}")
            editor.send_key("esc")
            if not editor.wait_gone("EditXR Integration Doctor"):
                raise AssertionError("Esc did not dismiss Integration Doctor")

            # Generate image via offline fixture provider -> consent preview -> Allow -> file written -> Undo.
            editor.palette("Generate image", expect="Generate image")
            if not editor.wait_for("Enter: preview"):
                raise AssertionError(f"image prompt did not open:\n{editor.screen_text()}")
            editor.send(b"red ridge")
            editor.send_key("enter")
            if not editor.wait_for("[ Deny ]"):
                raise AssertionError(f"image consent preview did not default to Deny:\n{editor.screen_text()}")
            # Send one Tab at a time with a generous repaint wait so load jitter cannot double-toggle back to Deny.
            focused_allow = False
            for _ in range(4):
                editor.send_key("tab", settle=0.0)
                if editor.wait_for("[ Allow ]", timeout=1.5):
                    focused_allow = True
                    break
            if not focused_allow:
                raise AssertionError(f"Tab did not focus [ Allow ] in consent preview:\n{editor.screen_text()}")
            editor.send_key("enter", settle=0.0)

            generated: list[Path] = []

            def _reference_inserted() -> bool:
                nonlocal generated
                generated = [p for p in img_dir.iterdir() if p.name != "post.md"]
                if len(generated) != 1:
                    return False
                status_row = editor.screen_lines()[-1]
                return (
                    "[+]" in status_row
                    and "| r1" in status_row
                    and "Generated image reference inserted" in status_row
                )

            if not editor.wait_until(_reference_inserted, timeout=10.0):
                raise AssertionError(
                    f"offline image generation did not insert reference into editor:\n{editor.screen_text()}"
                )
            asset = generated[0]
            expected_with_ref = f"![Generated image](./{asset.name})\n{orig_img_doc}"

            # Save once to prove the generated image reference truly entered the document.
            editor.send_key("ctrl+s", settle=0.0)
            if not editor.wait_until(
                lambda: "[+]" not in editor.screen_lines()[-1]
                and "| r1" in editor.screen_lines()[-1]
                and img_doc.read_text(encoding="utf-8") == expected_with_ref,
                timeout=10.0,
            ):
                raise AssertionError(
                    f"saved document missing generated image reference: {img_doc.read_text(encoding='utf-8')!r}"
                )

            # Undo removes the inserted reference (r1 -> r2 dirty) while keeping the generated PNG asset.
            editor.send_key("ctrl+z", settle=0.0)
            if not editor.wait_until(
                lambda: "[+]" in editor.screen_lines()[-1] and "| r2" in editor.screen_lines()[-1],
                timeout=10.0,
            ):
                raise AssertionError(f"Undo did not advance buffer to r2 dirty:\n{editor.screen_text()}")
            editor.send_key("ctrl+s", settle=0.0)
            if not editor.wait_until(
                lambda: "[+]" not in editor.screen_lines()[-1]
                and "| r2" in editor.screen_lines()[-1]
                and img_doc.read_text(encoding="utf-8") == orig_img_doc,
                timeout=10.0,
            ):
                raise AssertionError(f"Undo did not revert generated image reference: {img_doc.read_text()!r}")
            if not asset.is_file():
                raise AssertionError(f"Undo unexpectedly deleted generated asset {asset.name}")
            if editor.quit_clean() != 0:
                raise AssertionError("image demo session did not exit 0")

    return "migrate-config, byte-credit cap rc=2, --readonly/--line, high_contrast + NO_COLOR=1, trust prompt, offline AI image consent, F1 Doctor"


if __name__ == "__main__":
    run_example_main("08-config-trust-themes-images", run)
