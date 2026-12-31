# Scene Format

> حالة التوثيق (Phase 9، 2026-12-30): ✅ منفذ ومختبَر · 🟡 جزئي/منفذ بحدود صريحة أو غير مختبَر حيًا · 📋 مخطط فقط، غير موجود. لا ادعاء بلا دليل: الأرقام من تشغيلات مذكورة في TESTING.md.
> المصدر: فورك `this repository` (Sculta v0.6.0 MIT + إضافات الأنيميشن). الأرقام في `TESTING.md`.


## الحالي ✅
1. **Sculta-Pipe** (`.sculta`): نص، أجزاء مسماة `name = expr | op`،
   مواد `mat(...)`، groups/pivots/instancing 🟡، وحدات `units("mm")`.
   بدون `--scene` يُصدَّر آخر جزء معدَّل فقط ⚠️ (سلوك موثق في --help).
2. **Anim JSON**: يربط مشهدًا بـ timeline (انظر ANIMATION_ENGINE) ✅.
3. **تصدير/استيراد**: GLB (Y-up, PBR, UV) ✅، STL/OBJ/3MF/STEP/SVG/PNG ✅،
   وصيغ أخرى في الكود (gltf/usda/usdz/x3d/wrl/ply/off/amf/dae/vox/fbx/blend/dxf) 🟡
   — blend/fbx يحتاجان Blender خارجيًا 🟡.

## scene_x ✅ مدمجة في sculta-core
`crates/sculta-core/src/scene_x.rs` (2109 سطر):
- scene graph بمعرفات `u64` ثابتة لا تُعاد، parent/children،
  transform Euler، أنواع Mesh/Camera/Light/Character/Empty،
  material بسيط، visibility موروثة.
- JSON بإصدار: `format=sculta-scene-x`، `version=1`،
  roundtrip بت-ببت.
- transactions begin/commit/rollback + undo/redo بسقف 128 +
  revision أحادي.
- manifest بترقيم/فلاتر، inspect، validate
  (مكرر/parent مفقود/دورات...).
- `hardware_report` CPU: threads/ذاكرة من `/proc`، GPU ‏none صراحة.

### حدود scene_x
بحث خطي، snapshots كاملة، لا transactions متداخلة،
material بلا textures.

## تحديث Phase 3–8: صيغ/حالة جديدة 🟡
- `model_x`: استيراد/تصدير OBJ (v/vt/f، فهارس سالبة، fan-triangulation؛
  normals/groups/.mtl تُتجاهل) وSTL ascii+binary (بلا UV/مواد).
- حالة MCP x (meshes/actions/characters/sims/production/timeline/assets)
  **في ذاكرة الجلسة فقط** — لا صيغة حفظ/تحميل دائمة لها بعد 📋
  (scene_x JSON وحده المحفوظ بإصدار). إغلاق الخادم يفقدها.
- خطة تصدير production_x بيانات (ffmpeg argv + filter_complex + SRT
  مولّد) قابلة للفحص بايت-ببايت قبل التنفيذ ✅.
