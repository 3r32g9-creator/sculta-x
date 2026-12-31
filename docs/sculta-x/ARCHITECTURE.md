# Architecture

> حالة التوثيق (Phase 9، 2026-12-30): ✅ منفذ ومختبَر · 🟡 جزئي/منفذ بحدود صريحة أو غير مختبَر حيًا · 📋 مخطط فقط، غير موجود. لا ادعاء بلا دليل: الأرقام من تشغيلات مذكورة في TESTING.md.
> المصدر: فورك `this repository` (Sculta v0.6.0 MIT + إضافات الأنيميشن). الأرقام في `TESTING.md`.


## الطبقات ✅
```
sculta-cli (bin sculta) ─┐
sculta-mcp (stdio)      ─┼─> sculta-lang (Sculta-Pipe) ─> sculta-core
sculta-server (HTTP) 🟡 ─┤        هندسة/بوليان/رندر/تصدير/anim
sculta-wasm (cdylib) 🟡 ─┘
opt-in: sculta-cad / sculta-print / sculta-fem / sculta-sheet (bins مستقلة)
```
- `sculta-core` (128k سطر): mesh, boolean, primitives, ops, deform, curves,
  uv, remesh, repair, invariants, features, render(+camera), export/formats,
  import, scene, instancing, analytic/step_brep, anim (إضافة الفورك).
- `sculta-lang` (24.6k): parser/evaluator للغة pipe + compact، spec topics.
- default-members للبناء: core+lang+cli+mcp فقط؛ الباقي opt-in.
- إضافات الفورك محصورة في anim.rs (core+cli) وrender.rs/camera.rs — انظر AUDIT-BASELINE.

## مبادئ موروثة ✅
Watertight أولًا (strict rollback)، حتمية، صفر GPU، تبعيات شبه صفرية
(17 حزمة خارجية)، مخرجات نصية مضغوطة للوكلاء، Z-up داخليًا وY-up في glTF.

## مدمج هذه الجولة ✅
- `scene_x` في sculta-core (`crates/sculta-core/src/scene_x.rs`، 2109 سطر):
  scene graph بمعرفات u64 ثابتة لا تُعاد، parent/children، transform Euler،
  Mesh/Camera/Light/Character/Empty، material بسيط، visibility موروثة،
  JSON ‏`format=sculta-scene-x` `version=1` roundtrip بت-ببت، transactions
  begin/commit/rollback + undo/redo سقف 128 + revision أحادي،
  manifest بترقيم/فلاتر، inspect، validate، hardware_report CPU
  (threads/ذاكرة /proc، GPU ‏none صراحة). حدود: بحث خطي، snapshots كاملة،
  لا transactions متداخلة، material بلا textures.
- `rig` في sculta-core (`rig.rs` ‏~1300 سطر): skeleton بمعرفات ثابتة، FK،
  skinning LBS حتى 4 عظام مع normalization، IK ثنائي العظم تحليلي مع pole
  وحدود انحناء، pose blend، clip دوران/إزاحة مع slerp/loop. حدود:
  لا facial/blendshapes/retargeting/dual-quaternion/import-export،
  IK بلا twist، بحث خطي.
- MCP موسّع 4→21 أداة: 4 أصلية + 4 بصرية (`visual.rs`) + 13 x-tools
  (`x_tools.rs`، ~2,934 سطرًا) فوق وحدات Phase 3–7.
- اختبارات: وحدات Phase 3–7 ‏97 ناجحة، MCP ‏35+2، stdio فعلي 34 استدعاء (TESTING.md).

## تحديث Phase 3–8: وحدات x في sculta-core ✅
خمس وحدات std-only مستقلة ذاتيًا (رياضياتها الخاصة f64، لا تعتمد على باقي
النواة) موصولة في `lib.rs` كـ `pub mod`: `model_x` (1,373) / `anim_x`
(1,996) / `character_x` (1,866) / `sim_x` (2,079) / `production_x` (3,438).
الاستقلالية مقصودة: كل وحدة تُختبر وحدها، وثمنها تكرار أنواع Vec3/Mat4
وعدم تكامل مباشر مع mesh/scene الأصليين (الجسر هو MCP `x_tools.rs`،
~2,934 سطرًا، حالة جلسة بمعرفات u64 لا تُعاد، نتائج structuredContent +
أخطاء منظمة `ERR: {"error":{kind,message}}`). تنفيذ ffmpeg الوحيد في طبقة
MCP (`production_export execute`)؛ `production_x` نفسه بيانات نقية بلا
عمليات/ملفات/شبكة. لا تبعيات خارجية جديدة أُضيفت في Phase 3–8 🟡
(يُتحقق من Cargo.lock في DEPENDENCY_REGISTRY).
