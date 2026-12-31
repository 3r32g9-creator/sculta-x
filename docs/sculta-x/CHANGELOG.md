# Changelog — SCULTA X

> حالة التوثيق (Phase 9، 2026-12-30): ✅ منفذ ومختبَر · 🟡 جزئي/منفذ بحدود صريحة أو غير مختبَر حيًا · 📋 مخطط فقط، غير موجود. لا ادعاء بلا دليل: الأرقام من تشغيلات مذكورة في TESTING.md.
> المصدر: فورك `this repository` (Sculta v0.6.0 MIT + إضافات الأنيميشن). الأرقام في `TESTING.md`.


## 2026-12-30 — دمج scene_x + rig + MCP موسّع
- `scene_x` مدمجة في sculta-core (`crates/sculta-core/src/scene_x.rs`،
  2109 سطر): scene graph بمعرفات u64 ثابتة لا تُعاد، parent/children،
  transform Euler، Mesh/Camera/Light/Character/Empty، material بسيط،
  visibility موروثة، JSON ‏`format=sculta-scene-x` `version=1` roundtrip
  بت-ببت، transactions begin/commit/rollback + undo/redo سقف 128 +
  revision أحادي، manifest بترقيم/فلاتر، inspect، validate
  (مكرر/parent مفقود/دورات...)، hardware_report CPU (GPU ‏none صراحة).
  حدود: بحث خطي، snapshots كاملة، لا transactions متداخلة، بلا textures.
- `rig` مدمجة (`rig.rs` ‏~1300 سطر): skeleton بمعرفات ثابتة، FK،
  skinning LBS حتى 4 عظام مع normalization، IK ثنائي العظم تحليلي مع
  pole وحدود انحناء، pose blend، clip دوران/إزاحة مع slerp/loop.
  حدود: لا facial/blendshapes/retargeting/dual-quaternion/import-export،
  IK بلا twist، بحث خطي.
- MCP موسّع 4→8 أدوات (`crates/sculta-mcp/src/visual.rs`):
  viewport_capture ‏8 زوايا PNG كمحتوى صورة MCP فعلي، multiview_capture
  contact sheet معنونة+metadata، visual_compare، engine_capabilities.
  حدود: التقاط مربع 128–2048، PNG decoder ‏8-bit غير متداخل فقط،
  anim CLI فقط غير معروض MCP.
- اختبارات: `cargo test --release -p sculta-core --lib -- rig:: scene_x:: anim::`
  ‏= 39 ناجحًا 0 فاشل؛ MCP ‏29+2 ناجحة؛ stdio فعلي: 8 زوايا 512px
  بأحجام 7–32KB، sheet ‏1556×820، compare تغير 25.29%.

## 2026-12-30 — Audit & Docs (هذه الجولة)
- Audit فعلي للفورك + baseline رقمي (`AUDIT-BASELINE.md`): بدء/eval/رندر/anim/RAM/أحجام.
- إنشاء وثائق `docs/` العشرين بحالات منفذ/جزئي/مخطط/قيد-تنفيذ صريحة.
- لم يُعدَّل أي كود في الفورك ضمن هذه المهمة.

## قبل SCULTA X (فورك محلي فوق Sculta v0.6.0 MIT)
- نظام أنيميشن keyframes/modifiers/كاميرا/إضاءة + أمر `sculta anim` + مثال 61 جزءًا/36ث.
- رندر سينمائي: gradient، إضاءة ملونة، bloom/vignette، ظل أرضي للكاميرا الحرة، AA على مسار الكاميرا، إصلاح emissive sRGB.
- التفاصيل في `FORK-CHANGES.md` داخل الفورك.

## الأصل
Sculta v0.6.0 (MIT) — تاريخه عند upstream، لا يُعاد سرده هنا.

## 2026-12-30 — Phase 3–8: وحدات x + MCP ‏21 أداة
- `model_x` (1,373 سطرًا، 22 اختبارًا): mesh مثلثات std-only، primitives،
  OBJ/STL ascii+binary، تحرير (extrude/inset/bevel على مثلث واحد،
  subdivide midpoint، mirror بلا weld، solidify، decimate ساذج)،
  modifier stack، sculpt brushes (بلا dynamic topology)، graph إجرائي،
  UV planar/box، تحقق watertight/manifold تقريبي.
  **boolean_union تقريبي (لصق قشرتين) لا CSG.**
- `anim_x` (1,996، 22): F-curves scalar (constant/linear/Bezier)، actions،
  dope sheet، graph editor، layers، NLA، pose library + مرآة، onion/trail،
  contact-sheet بيانات، كشف عيوب Proven/Heuristic.
- `character_x` (1,866، 11): شخصية مدمجة واحدة ملساء، auto-weights،
  LBS + blendshapes تعبير/viseme قبل skinning، تجويف فم، lip-sync،
  retarget (bind correction + مقياس ساق + محاور).
- `sim_x` (2,079، 24): rigid انتقالي AABB/كرات (impulse+احتكاك، بلا
  عزم/CCD/نوم)، cloth Verlet (بلا self-collision)، جسيمات، terrain
  fBm + scatter، كاميرا/إضاءة حسابية، compositing RGBA، render queue منطق.
- `production_x` (3,438، 18): productions/sequences/shots، timeline
  (trim/split/ripple/speed/transitions/sync)، خطة تصدير ffmpeg كبيانات
  + SRT، مكتبة أصول بفحص تراخيص صارم، capability registry، workflows
  ببصمة حتمية، job queue تعاونية، self-correction بسقف 16.
  مجموع اختبارات الوحدات الخمس: **97 ناجحًا**.
- MCP ‏8→21 أداة (`x_tools.rs` ~2,934 سطرًا): mesh_op/mesh_inspect/
  anim_op/anim_evaluate/character_op/character_face/sim_op/
  sim_environment/production_project/production_timeline/
  production_export/production_assets/production_agent. حالة جلسة
  بمعرفات u64 لا تُعاد، structuredContent + أخطاء منظمة، رفض وسائط
  مجهولة. `production_export execute` يشغّل ffmpeg فعليًا في طبقة MCP
  (SRT أولًا، تحقق ffprobe، متزامن بلا إلغاء أثناء التشغيل).
- اختبارات MCP: 35+2 ناجحة؛ stdio فعلي 34 استدعاءً (21 أداة، PNG
  mesh/character/face، MP4 ‏58,179 بايت/2.0ث). لا تبعيات خارجية جديدة.

## 2026-12-30 — Phase 9: توثيق واختبارات شاملة (هذه الجولة)
- تحديث وثائق `docs/` العشرين بحالات منفذ/جزئي/مخطط بعد Phase 3–8،
  وKNOWN_LIMITATIONS شاملة، وROADMAP بحالة المراحل 0–9.
- تحديث مهارة `sculta_rust` وجدول أدوات MCP الـ21 في AGENTS.md الفورك.
- تشغيل اختبارات workspace ببروفايل ci: **1333 ناجحًا، 2 فاشل**
  (ميزانيتا زمن أداء؛ overlap نجح منفردًا 0.483s، وsculta-cad بقي
  91.83ms مقابل 50ms على CPU مقيد). `--release` الكامل لم يكتمل
  تجميعه بسقف 25 دقيقة (LTO+codegen-units=1). التفاصيل TESTING.md.
- لا نشر/رفع/دفع؛ لا تغيير كود في هذه الجولة إلا ما يذكره TESTING.
