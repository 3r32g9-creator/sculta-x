# Rigging System

> حالة التوثيق (Phase 9، 2026-12-30): ✅ منفذ ومختبَر · 🟡 جزئي/منفذ بحدود صريحة أو غير مختبَر حيًا · 📋 مخطط فقط، غير موجود. لا ادعاء بلا دليل: الأرقام من تشغيلات مذكورة في TESTING.md.
> المصدر: فورك `this repository` (Sculta v0.6.0 MIT + إضافات الأنيميشن). الأرقام في `TESTING.md`.


## rig ✅ مدمجة في sculta-core
`rig.rs` ‏(~1300 سطر):
- skeleton بمعرفات ثابتة، FK.
- skinning LBS حتى 4 عظام مع normalization.
- IK ثنائي العظم تحليلي مع pole وحدود انحناء.
- pose blend.
- clip دوران/إزاحة مع slerp/loop.
- مختبَرة ضمن: `cargo test --release -p sculta-core --lib -- rig:: scene_x:: anim::`
  ‏= 39 ناجحًا 0 فاشل (المجموع للثلاثة).

## حدود صريحة
لا facial/blendshapes/retargeting/dual-quaternion/import-export،
IK بلا twist، بحث خطي. لا ادعاء تكامل أبعد مما ذُكر هنا.

## تحديث Phase 5: فوق rig — character_x 🟡
rig نفسه لم يتغير (حدوده أعلاه قائمة: لا import-export/dual-quaternion،
IK بلا twist). فوقه `character_x` يضيف: auto-weights (مسافة عظام top-4 +
تنعيم Laplacian)، تشوه LBS فعلي لشخصية مدمجة واحدة، blendshapes
تعبير/viseme، lip-sync، وretarget (خريطة أسماء + تصحيح bind + مقياس
ساق + تصحيح محاور) — لكن عبر MCP retarget على الهيكل المدمج فقط،
و**لا استيراد rig خارجي** 📋. التفاصيل في CHARACTER_PIPELINE.
