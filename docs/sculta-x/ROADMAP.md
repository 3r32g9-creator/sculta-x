# Roadmap — مراحل 0–9

> حالة التوثيق (Phase 9، 2026-12-30): ✅ منفذ ومختبَر · 🟡 جزئي/منفذ بحدود صريحة أو غير مختبَر حيًا · 📋 مخطط فقط، غير موجود. لا ادعاء بلا دليل: الأرقام من تشغيلات مذكورة في TESTING.md.
> تعريفات المراحل من `../DIRECTIVE.md` §33 كما هي؛ الحالة من الـ Audit الفعلي للفورك الحالي.

| مرحلة | التعريف (DIRECTIVE §33) | الحالة الفعلية بعد Phase 9 (2026-12-30) |
|---|---|---|
| 0 جدوى وإثبات معمارية | headless، نواة Sculta، مشهد حقيقي، CPU-only، صورة مرندرة، معلومات مشهد عبر MCP، حفظ مشروع | ✅ منفذ ومختبَر جزئيًا: headless/CPU/رندر ✅؛ MCP ‏21 أداة مختبَر stdio؛ scene_x JSON roundtrip بت-ببت. حفظ حالة x غير موجود 🟡 |
| 1 نواة | معمارية معيارية، scene graph، مشروع، كائنات، هندسة، transactions، فحص حالة | ✅ أساس منفذ: scene_x (معرفات u64، transactions، undo/redo ‏128، manifest/inspect/validate). حدود: بحث خطي، snapshots كاملة، لا transactions متداخلة، material بلا textures |
| 2 ذكاء بصري | رندر CPU، التقاط متعدد الزوايا، فحص منظم، مقارنة بصرية، صور عبر MCP | ✅ أساس منفذ ومختبَر stdio: viewport ‏8 زوايا، multiview sheet، visual_compare، engine_capabilities + صور mesh/character/comp. حدود: مربع 128–2048، PNG ‏8-bit غير متداخل |
| 3 نمذجة | تحرير mesh، modifiers، إجرائي، نحت أساسي، UV، خامات، استيراد | 🟡 منفذ جزئيًا ومختبَر (model_x ‏22 اختبارًا + mesh_op/mesh_inspect): primitives/OBJ-STL/تحرير/modifier stack/sculpt brushes/graph/UV planar-box. حدود: boolean_union تقريبي لا CSG، face ops مثلث واحد، decimate ساذج، مواد وصفية بلا sampling |
| 4 نواة أنيميشن | بيانات، timeline، keyframes، interpolation، dope sheet، graph APIs، تقييم، معاينات | 🟡 منفذ جزئيًا ومختبَر (anim_x ‏22 + anim_op/anim_evaluate) فوق anim.json/rig clip: F-curves scalar/dope/graph/layers/NLA/pose library/onion/trail/defects. حدود: لا quaternion curves هنا، لا محرر GUI، anim.json CLI فقط |
| 5 شخصية وrigging | هياكل، skinning، IK/FK، وجه، retargeting، poses | 🟡 منفذ جزئيًا ومختبَر (rig + character_x ‏11 + character_op/face): FK/LBS/IK ثنائي، شخصية مدمجة واحدة، auto-weights، blendshapes/visemes/lip-sync، retarget. حدود: لا استيراد rig خارجي، IK بلا twist، وجه stylised |
| 6 إنتاج سينمائي متقدم | كاميرات، إضاءة، بيئات، رندر، فيزياء، جسيمات، شعر، compositing | 🟡 منفذ جزئيًا ومختبَر (sim_x ‏24 + sim_op/sim_environment): كاميرا/إضاءة حسابية، terrain/scatter، rigid انتقالي AABB، cloth Verlet، جسيمات، comp RGBA. حدود: لا عزم/CCD/سوائل/شعر، DOF حساب لا blur، glare تقريبي |
| 7 فيديو وإنتاج | لقطات، sequences، مونتاج، صوت، مزامنة، تصدير نهائي | 🟡 منفذ جزئيًا ومختبَر (production_x + production_project/timeline/export): shots/timeline/trim/split/transitions/sync، خطة ffmpeg كبيانات وتنفيذ فعلي + ffprobe + SRT. حدود: مسار فيديو واحد في التجميع، تنفيذ متزامن بلا إلغاء، لا توليد/مزامنة صوت ذكية، حالة بلا حفظ |
| 8 استقلال وكيل | MCP موسّع، workflows، فهم مشهد، تحقق بصري، تصحيح تلقائي | 🟡 منفذ جزئيًا ومختبَر stdio (21 أداة، 34 استدعاءً): capability registry، workflows ببصمة حتمية، job queue تعاونية، self-correction محدود بسقف 16 في production_x، فحص بصري/عيوب بأدلة موسومة. حدود: لا تصحيح تلقائي شامل للمشاهد، لا حفظ حالة، فهم دلالي/ML غير موجود 📋 |
| 9 تحسين وإصدار | استقرار، سرعة CPU، ذاكرة، موثوقية، وثائق، توافق | 🟡 جارٍ: وثائق العشرين محدثة، مهارة sculta_rust وAGENTS الفورك محدثان، اختبارات workspace ببروفايل ci: 1333 ناجحًا/2 فاشل أداء (TESTING). 📋 لم يتم: إصدار عام، قياسات أداء x، fuzzing، NOTICE، حفظ دائم لحالة x |

لا مرحلة «مكتملة» بالمعنى الإنتاجي الكامل؛ ✅/🟡 أعلاه تعني منفذًا ومختبَرًا
ضمن الحدود المذكورة في KNOWN_LIMITATIONS، لا جاهزية إصدار.
