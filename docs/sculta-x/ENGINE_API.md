# Engine API

> حالة التوثيق (Phase 9، 2026-12-30): ✅ منفذ ومختبَر · 🟡 جزئي/منفذ بحدود صريحة أو غير مختبَر حيًا · 📋 مخطط فقط، غير موجود. لا ادعاء بلا دليل: الأرقام من تشغيلات مذكورة في TESTING.md.
> المصدر: فورك `this repository` (Sculta v0.6.0 MIT + إضافات الأنيميشن). الأرقام في `TESTING.md`.


## CLI ✅ (مُتحقق: --help/--version/spec/eval/lint/inspect/anim/doctor)
`eval|lint|render|draw|anim|inspect|convert|ledger|spec|doctor|version|help`
- أكواد خروج: 0 نجاح، 1 خطأ سكربت/IO، 2 استخدام خاطئ، 3 فشل strict manifold ✅.
- `eval --strict --scene --out F --render P --draw S [--critique] [--json] [--aa] [--size] [--view]`
- `anim [--out DIR] [--fps] [--duration] [--width] [--height] [--aa] [--jobs] [--start-frame] [--frames] anim.json` ✅
- `spec [--topic deform|curves|uv|remesh|scene|patterns|stdlib|limits] [--gbnf]` 🟡 (spec الأساسي ✅، topics لم تُفتح كلها)
- Sandbox: `--no-fs` / `--fs-root DIR` 🟡 (في الكود/المساعدة، لم يُختبر هجوميًا)

## Rust API 🟡 (في الكود، لم تُبنَ أمثلة خارجية هذه الجولة)
- `sculta_core::render::{PreviewOptions, RenderStyle, render_camera_styled_png_bytes, render_quad_png_bytes, render_blueprint_svg_string, …}`
- `sculta_core::anim::{AnimFile, PartTrack, PartKey, Modifier, CameraTrack, StyleKey, easing, build_frame_mesh}`
- وحدات عامة: mesh, boolean, primitives, ops, deform, curves, uv, remesh,
  repair, invariants, features, export, import, scene, instancing, units.
- لا استقرار API مضمون (0.6.0)؛ لا semver contract موثق 📋.

## JS/WASM 🟡
`wasm/sculta.wasm` جاهز (3.45 MB) وحزمة npm في الأصل؛ لم يُشغَّل هذه الجولة.

## مدمج هذه الجولة ✅
- وحدات Rust جديدة في sculta-core: `scene_x`
  (`crates/sculta-core/src/scene_x.rs`، 2109 سطر؛ JSON
  `format=sculta-scene-x` `version=1`) و`rig` (`rig.rs` ‏~1300 سطر).
- MCP: 21 أداة (4 أصلية + 4 بصرية + 13 x-tools) — انظر MCP_API.
  anim.json (أجزاء صلبة) CLI فقط؛ anim_x معروض عبر anim_op/anim_evaluate.

## تحديث Phase 3–8: Rust API للوحدات x 🟡
وحدات عامة جديدة في `sculta_core`: `model_x`, `anim_x`, `character_x`,
`sim_x`, `production_x` (إلى جانب `scene_x`, `rig`, `anim`). كلها
std-only وf64 وحتمية، بلا استقرار API مضمون (0.6.0). السطح العملي
للوكلاء هو MCP ‏21 أداة (MCP_API) لا Rust مباشرة. لا أوامر CLI جديدة
للوحدات x 📋 (CLI كما هو + `anim`).
