# Animation Engine

> حالة التوثيق (Phase 9، 2026-12-30): ✅ منفذ ومختبَر · 🟡 جزئي/منفذ بحدود صريحة أو غير مختبَر حيًا · 📋 مخطط فقط، غير موجود. لا ادعاء بلا دليل: الأرقام من تشغيلات مذكورة في TESTING.md.
> المصدر: فورك `this repository` (Sculta v0.6.0 MIT + إضافات الأنيميشن). الأرقام في `TESTING.md`.


## منفذ ✅ (فورك؛ `core/src/anim.rs` 868 سطرًا + `cli/src/anim.rs` 244)
- مستند JSON: fps/duration/width/height/scene/style/style_keys/camera/parts.
- قنوات لكل جزء: pos/rot(Euler)/rot_axis/scale/color/alpha/emissive/
  emissive_strength/metallic/roughness/transmission — استيفاء مستقل لكل قناة.
- Easing: linear, ease/cubic/quart/sine in-out variants, back, elastic_out,
  bounce_out, steps(n) 🟡 (القائمة من الكود/FORK-CHANGES؛ لم تُختبر كل منحنى).
- Modifiers: spin, orbit, bob/sway, pulse, rise.
- كاميرا: keys صريحة أو orbit_keys (azimuth/elevation/radius/target/fov).
- إضاءة/ستايل متحركة عبر style_keys. الهندسة تُقيَّم مرة واحدة؛ كل فريم
  transforms+مواد فقط. جزء مجهول في track = خطأ قبل كتابة أي فريم 🟡.
- إخراج PNG مرقّم متوازيًا (--jobs) مع ملخص توقيت ✅.

## clip في rig ✅ (أساس، منفصل عن anim أعلاه)
`rig.rs` ‏(~1300 سطر): clip دوران/إزاحة مع slerp/loop، pose blend،
FK، skinning LBS حتى 4 عظام مع normalization، IK ثنائي العظم تحليلي
مع pole وحدود انحناء. مختبَر ضمن 39 اختبارًا ناجحًا
(`rig:: scene_x:: anim::`، 0 فاشل).

## حدود 📋
لا facial/blendshapes/retargeting/dual-quaternion/import-export في rig،
IK بلا twist؛ لا morph/physics/motion-blur، لا صوت/مزامنة صوت،
لا محرر timeline GUI، JSON فقط. anim.json CLI فقط (anim_x معروض MCP، أدناه).
تجميع فيديو (ffmpeg) خارج المحرك.

## تحديث Phase 4: anim_x ✅ (مختبَر، 22 اختبار وحدة)
`anim_x.rs` (1,996 سطرًا) نظام تأليف/تقييم منفصل عن anim.json وrig:
F-curves **scalar فقط** (constant/linear/cubic-Bezier بمقابض)، actions
(قنوات مسماة مثل `hip.pos.x`)، dope sheet (move/scale/delete/duplicate
بنطاق)، graph editor (قيم/أزمنة/مقابض/auto-handles Catmull-Rom/تنعيم)،
layers (base/additive/override بوزن وكتم وترتيب)، NLA strips (offset/
تكرار كسري أو لانهائي/speed/crossfade)، pose library (حفظ/استعادة/دمج/
مرآة L-R بقواعد أسماء)، onion skinning وmotion trails، contact-sheet
كبيانات اختيار فريمات، وكشف عيوب رقمي (قفزات موضع، طفرات سرعة، انزلاق
قدم تقريبي، اختراق كرات تقريبي) موسوم `Proven` أو `Heuristic` ولا يُرقّى.
معروض MCP: `anim_op` + `anim_evaluate`.
حدود 🟡: لا منحنيات quaternion/slerp هنا (في rig)، القيم تثبت خارج نطاق
المفاتيح (لا extrapolation)، المرآة heuristic أسماء، لا صيغة ملف ولا
رندر ولا IK في الوحدة، وربط القنوات بالعظام/الأجزاء على المستدعي.
