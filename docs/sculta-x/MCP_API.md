# MCP API

> حالة التوثيق (Phase 9، 2026-12-30): ✅ منفذ ومختبَر · 🟡 جزئي/منفذ بحدود صريحة أو غير مختبَر حيًا · 📋 مخطط فقط، غير موجود. لا ادعاء بلا دليل: الأرقام من تشغيلات مذكورة في TESTING.md.
> المصدر: فورك `this repository` (Sculta v0.6.0 MIT + إضافات الأنيميشن). الأرقام في `TESTING.md`.


## الأساسي+البصري ✅ (8 من 21 أداة، مختبَر stdio فعليًا)
خادم stdio JSON-RPC 2.0 في `crates/sculta-mcp/src/main.rs` (2,550 سطرًا)
+ `crates/sculta-mcp/src/visual.rs`، 8 أدوات (4 أصلية + 4 بصرية جديدة):
| أداة | الغرض |
|---|---|
| eval | تنفيذ Sculta-Pipe مع حالة دائمة، strict rollback، out[] للتصدير/الرندر في دور واحد |
| inspect | invariants / جزء محدد / lint / topic spec |
| tx | checkpoint/rollback/undo/reset |
| export | glb/step/3mf/stl/obj/svg/blend/png، paths[] وscene وview |
| viewport_capture | صورة PNG كمحتوى صورة MCP فعلي بثماني زوايا: front/back/left/right/top/iso named + bottom/three-quarter عبر free-camera |
| multiview_capture | contact sheet معنونة + metadata |
| visual_compare | changed pixels / RMSE / bbox / diff image |
| engine_capabilities | CPU/ذاكرة، GPU ‏none صراحة |
- تقييد ملفات: `--root` / `SCULTA_MCP_ROOT`؛ الافتراضي غير مقيد ⚠️ (doctor أكّد).
- anim.json CLI فقط؛ anim_x عبر anim_op/anim_evaluate (أدناه).

## اختبار فعلي ✅
- اختبارات MCP وقتها: ‏29+2 (الآن 35+2، أدناه).
- stdio فعلي: 8 زوايا 512px بأحجام 7–32KB، sheet ‏1556×820،
  visual_compare تغير 25.29%.

## حدود
التقاط مربع 128–2048؛ PNG decoder ‏8-bit غير متداخل فقط؛
anim.json CLI فقط (anim_x معروض MCP).

## Phase 8: ‏13 أداة x (المجموع 21) ✅ مختبَرة stdio
`crates/sculta-mcp/src/x_tools.rs` (~2,934 سطرًا): أدوات مجمعة بالأفعال
(`action` إلزامي)، حالة جلسة بمعرفات u64 ثابتة لا تُعاد، نتائج
`structuredContent` + نص JSON، أخطاء منظمة، ورفض الوسائط المجهولة
(اختبار يبقي schema وجدول الوسائط متطابقين). الأصلي 8 بلا تغيير.

| أداة | الوحدة | أفعال/قدرات | حدود صريحة |
|---|---|---|---|
| mesh_op | model_x | create primitive / import OBJ-STL / edit / modifier stack / sculpt / graph إجرائي / list / remove | boolean_union تقريبي (لصق قشرتين) **لا CSG**؛ face ops على مثلث واحد؛ decimate ساذج |
| mesh_inspect | model_x | summary / validate / export OBJ-STL (root-checked) / render PNG أمامي فعلي | painter rasterizer للفحص لا PBR |
| anim_op | anim_x | create/add_curve/insert_key/remove_key/dope/graph/pose_library/summary/list/remove | قنوات scalar فقط |
| anim_evaluate | anim_x | sample/layers/nla/contact_sheet/onion/trail/defects | أدلة Proven/Heuristic محفوظة لا تُرقّى |
| character_op | character_x | build/inspect/deform (PNG + OBJ اختياري)/retarget/list/remove | شخصية مدمجة واحدة؛ retarget على هيكلها |
| character_face | character_x | lipsync_sample/face_state/render (PNG قصّ رأس) | visemes stylised |
| sim_op | sim_x | world/cloth/emitter create+step/state/list/remove | انتقالي AABB بلا عزم/CCD؛ خطوات ≤10,000/استدعاء، dt في (0,1]، مواضع ≤200 في الرد |
| sim_environment | sim_x | terrain/scatter/camera FOV-DOF/lighting EV-kelvin/comp على PNG حقيقي | alpha_over غير معروض؛ PNG ‏8-bit غير متداخل |
| production_project | production_x | productions/sequences/shots + inspect/manifest/validate | حالة جلسة واحدة في الذاكرة |
| production_timeline | production_x | tracks/clips/trim/split/move/ripple/speed/transitions/markers/sync_report/validate/state | timeline جلسة واحد؛ clips نفس المسار لا تتداخل |
| production_export | production_x | plan (بيانات+ffmpeg argv+SRT) / render_steps / execute (ffmpeg فعلي + ffprobe) | تنفيذ متزامن بلا إلغاء أثناء التشغيل؛ أول مسار فيديو غير مكتوم فقط |
| production_assets | production_x | add/search/categories/tags/duplicates/license_check/license_audit/remove | غير المُتحقق/المجهول يفشل تجاريًا |
| production_agent | production_x | capabilities/check_limits/workflows (بصمة حتمية)/job queue تعاونية | لا خيوط؛ العامل خارجي |

## اختبار فعلي Phase 8 ✅
`cargo test -p sculta-mcp`: ‏35 ناجحًا + 2 root-args (6 اختبارات x-tools
شاملة جديدة). جلسة stdio JSON-RPC حقيقية
(`local stdio test script (not included)`): ‏21 أداة مدرجة،
34 استدعاءً متحققًا منها تشمل PNG فعليًا (mesh/character/face) وتنفيذ
ffmpeg حقيقيًا (MP4 ‏58,179 بايت، ffprobe ‏2.0 ث).
حدود: لا حفظ دائم لحالة x (تضيع بإغلاق الخادم)، مشروع/timeline جلسة
واحد، و`--root` يحصر ملفات الاستيراد/التصدير/التركيب عند تمريره.
