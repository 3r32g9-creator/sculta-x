# Visual Intelligence

> حالة التوثيق (Phase 9، 2026-12-30): ✅ منفذ ومختبَر · 🟡 جزئي/منفذ بحدود صريحة أو غير مختبَر حيًا · 📋 مخطط فقط، غير موجود. لا ادعاء بلا دليل: الأرقام من تشغيلات مذكورة في TESTING.md.
> المصدر: فورك `this repository` (Sculta v0.6.0 MIT + إضافات الأنيميشن). الأرقام في `TESTING.md`.


## موجود ✅/🟡
- ✅ تقارير نصية لكل eval: V/F/WT/NM/B/genus/volume/bbox/tags/diff — «رؤية» الوكيل الأولى.
- ✅ `lint --json`: clean/contacts/findings/warnings (مُتحقق على مشهد بسيط: clean).
- ✅ `inspect` ملف: أجزاء، planes، cylinders (bore/boss)، wall thickness، symmetry.
- 🟡 critique profiles (general/mechanical/print/visual): كشف أجزاء عائمة/جدران رقيقة/تداخلات — في الكود، لم يُختبر بمشهد معيب مقصودًا هذه الجولة.
- 🟡 features()/section()/clearance()/swing_clear() داخل اللغة.
- ✅ رندر preview سريع (512 في ~8ms شاملًا eval) لفحص بصري فعلي.
- ✅ MCP بصري (`crates/sculta-mcp/src/visual.rs`، 4 أدوات جديدة ضمن 8):
  `viewport_capture` صورة PNG كمحتوى صورة MCP فعلي بثماني زوايا
  (front/back/left/right/top/iso named + bottom/three-quarter عبر
  free-camera)، `multiview_capture` contact sheet معنونة+metadata،
  `visual_compare` ‏(changed pixels/RMSE/bbox/diff image)،
  `engine_capabilities` ‏(CPU/ذاكرة، GPU ‏none صراحة).
- ✅ اختبار stdio فعلي: 8 زوايا 512px بأحجام 7–32KB، sheet ‏1556×820،
  compare تغير 25.29%؛ اختبارات MCP وقتها ‏29+2 (الآن 35+2).

## حدود
التقاط مربع 128–2048؛ PNG decoder ‏8-bit غير متداخل فقط.

## غير موجود 📋
لا نموذج رؤية/ML، لا نقد جمالي تلقائي، لا كشف «الشكل غلط» دلاليًا.
المقارنة الحالية قياسية حتمية (pixels/RMSE/bbox) لا دلالية.

## تحديث Phase 4/8 ✅/🟡
- صور فحص جديدة عبر MCP: mesh أمامي (`mesh_inspect render`)، شخصية
  مشوّهة كاملة وقصّ رأس (`character_op/character_face`)، وناتج comp PNG
  (`sim_environment comp`) — كلها محتوى صورة MCP فعلي مختبَر stdio.
- كشف عيوب حركة رقمي في anim_x (`anim_evaluate defects`): قفزات/طفرات/
  انزلاق قدم/اختراق كرات بأدلة Proven/Heuristic صريحة — قياسي حتمي،
  لا دلالي ولا ML 📋 كما كان.
- contact_sheet في anim_x بيانات اختيار فريمات (لا صورة)؛ الصورة
  المعنونة من multiview_capture.
