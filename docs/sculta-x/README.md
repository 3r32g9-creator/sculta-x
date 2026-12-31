# SCULTA X — وثائق

> حالة التوثيق (Phase 9، 2026-12-30): ✅ منفذ ومختبَر · 🟡 جزئي/منفذ بحدود صريحة أو غير مختبَر حيًا · 📋 مخطط فقط، غير موجود. لا ادعاء بلا دليل: الأرقام من تشغيلات مذكورة في TESTING.md.
> المصدر: فورك `this repository` (Sculta v0.6.0 MIT + إضافات الأنيميشن). الأرقام في `TESTING.md`.


SCULTA X هو تطوير فوق فورك Sculta v0.6.0 (MIT): محرك نمذجة/رندر/أنيميشن
ثلاثي الأبعاد headless بـ Rust خالص، CPU فقط، موجّه لوكلاء AI (CLI + MCP).

## ما يعمل اليوم فعلًا ✅
- لغة Sculta-Pipe: primitives، بوليان watertight، مواد PBR، مشاهد متعددة الأجزاء.
- تصدير GLB/STL/OBJ/3MF/STEP/SVG/PNG (مُتحقق) وصيغ أخرى في الكود 🟡.
- رندر CPU: studio quad/iso + كاميرا حرة سينمائية (gradient، إضاءة ملونة، bloom، vignette، ظل أرضي، AA 2×).
- أنيميشن keyframes لكل جزء + كاميرا + إضاءة + modifiers إجرائية → تسلسل PNG (`sculta anim`).
- Lint/critique حتمي، inspect للملفات، spec مضغوط للوكلاء (~2.1 KB).
- `scene_x` مدمجة في `sculta-core` (`crates/sculta-core/src/scene_x.rs`، 2109 سطر):
  scene graph بمعرفات `u64` ثابتة لا تُعاد، parent/children، transform Euler،
  أنواع Mesh/Camera/Light/Character/Empty، material بسيط، visibility موروثة،
  JSON بإصدار `format=sculta-scene-x` `version=1` roundtrip بت-ببت،
  transactions begin/commit/rollback + undo/redo بسقف 128 + revision أحادي،
  manifest بترقيم/فلاتر، inspect، validate، و`hardware_report` CPU
  (threads/ذاكرة من `/proc`، GPU ‏none صراحة).
- `rig` مدمجة (`rig.rs` ‏~1300 سطر): skeleton بمعرفات ثابتة، FK، skinning LBS
  حتى 4 عظام مع normalization، IK ثنائي العظم تحليلي مع pole وحدود انحناء،
  pose blend، وclip دوران/إزاحة مع slerp/loop.
- MCP موسّع 4→21 أداة (8 أساسية/بصرية + 13 x-tools، انظر MCP_API) (`crates/sculta-mcp/src/visual.rs`): `viewport_capture`
  (PNG كمحتوى صورة MCP فعلي، 8 زوايا)، `multiview_capture` (contact sheet
  معنونة+metadata)، `visual_compare`، `engine_capabilities`.

## ما لا يوجد بعد 📋 (بعد Phase 3–8؛ التفاصيل أدناه وفي KNOWN_LIMITATIONS)
motion blur، refraction حقيقي، GUI، صوت توليدي، CSG حقيقي، استيراد
شخصية خارجية، حفظ دائم لحالة x. الفيزياء/الوجه/retargeting موجودة
جزئيًا بحدود صريحة (sim_x انتقالي، character_x شخصية واحدة stylised).

## خريطة الوثائق
AUDIT-BASELINE (أرقام) · ARCHITECTURE · ROADMAP · DEPENDENCY_REGISTRY ·
LICENSES · ENGINE_API · MCP_API · VISUAL_INTELLIGENCE · CPU_RENDERING ·
ANIMATION_ENGINE · RIGGING_SYSTEM · CHARACTER_PIPELINE · SCENE_FORMAT ·
RENDERING_SYSTEM · ASSET_SYSTEM · PERFORMANCE · SECURITY · TESTING ·
KNOWN_LIMITATIONS · CHANGELOG

## تحديث Phase 3–9 (2026-12-30) ✅/🟡
وحدات جديدة مدمجة في `sculta-core` (كلها std-only، CPU، حتمية) و13 أداة
MCP إضافية (`x_tools.rs`) — المجموع **21 أداة MCP**:
- `model_x` (Phase 3، 1,373 سطرًا، 22 اختبارًا): mesh مثلثات، primitives،
  استيراد/تصدير OBJ/STL، تحرير، modifier stack، sculpt brushes، graph إجرائي.
- `anim_x` (Phase 4، 1,996 سطرًا، 22): F-curves scalar، dope sheet، graph
  editor، layers، NLA، pose library، onion/trail، كشف عيوب بأدلة Proven/Heuristic.
- `character_x` (Phase 5، 1,866 سطرًا، 11): شخصية مدمجة واحدة ملساء،
  auto-weights، LBS، blendshapes تعبير/viseme، lip-sync، retarget.
- `sim_x` (Phase 6، 2,079 سطرًا، 24): rigid انتقالي AABB، cloth Verlet،
  جسيمات، terrain/scatter، رياضيات كاميرا/إضاءة، compositing على RGBA.
- `production_x` (Phase 7+8، 3,438 سطرًا، 18): productions/shots، timeline
  مونتاج، خطة تصدير ffmpeg كبيانات (+تنفيذ في طبقة MCP)، مكتبة أصول
  بفحص تراخيص صارم، capability registry، workflows، job queue.
المجموع 97 اختبار وحدة ناجحًا للوحدات الخمس؛ MCP ‏35+2؛ جلسة stdio فعلية
34 استدعاءً متحققًا منها. الحدود الصريحة في KNOWN_LIMITATIONS — خصوصًا:
boolean_union تقريبي لا CSG، فيزياء بلا دوران/عزم، شخصية واحدة مدمجة،
حالة MCP في الذاكرة بلا حفظ دائم، لا GUI ولا GPU ولا صوت توليدي.
