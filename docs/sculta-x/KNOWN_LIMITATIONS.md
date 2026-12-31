# Known Limitations (صريحة)

> حالة التوثيق (Phase 9، 2026-12-30): ✅ منفذ ومختبَر · 🟡 جزئي/منفذ بحدود صريحة أو غير مختبَر حيًا · 📋 مخطط فقط، غير موجود. لا ادعاء بلا دليل: الأرقام من تشغيلات مذكورة في TESTING.md.
> المصدر: فورك `this repository` (Sculta v0.6.0 MIT + إضافات الأنيميشن). الأرقام في `TESTING.md`.


1. rig أساس فقط: لا facial/blendshapes/retargeting/dual-quaternion/
   import-export، IK ثنائي العظم بلا twist، بحث خطي؛ skinning LBS حتى
   4 عظام. لا morph/physics/motion-blur/refraction/GI حقيقية.
2. أنيميشن الأجزاء صلبة؛ clip في rig دوران/إزاحة مع slerp/loop؛
   لا صوت ولا محرر timeline؛ JSON فقط.
3. سقف رندر 2048px/ضلع؛ AA داخلي 2× ومكلف (~4–5× زمن quad).
4. بدون `--scene` يُصدَّر آخر جزء فقط — مصدر أخطاء صامتة للوكلاء ⚠️.
5. MCP ‏21 أداة مختبَر stdio فعليًا، لكن anim.json CLI فقط (anim_x معروض)؛
   التقاط viewport مربع 128–2048؛ PNG decoder ‏8-bit غير متداخل فقط.
6. MCP root غير مقيد افتراضيًا.
7. 3MF منتفخ الحجم (~9× GLB لنفس المشهد) — سبب غير مشخص بعد.
8. blend/fbx يعتمدان على Blender خارجي 🟡؛ قراءة STEP تحتاج sculta-cad 🟡.
9. أعداد الاختبارات الحالية في TESTING.md (Phase 9)؛ حالة WASM/JS
   وserver غير مُتحققة حيًا.
10. حدود لغة: 4096 عبارة، 200k وجه/جزء، وغيرها (في spec).
11. لا GUI، لا تعاون لحظي، لا سحابة — headless محلي فقط.
12. scene_x: بحث خطي، snapshots كاملة، لا transactions متداخلة،
    material بسيط بلا textures؛ undo/redo بسقف 128.
13. `hardware_report`/`engine_capabilities`: CPU فقط (threads/ذاكرة
    من `/proc`)، GPU ‏none صراحة — لا كشف GPU.

## حدود Phase 3–8 (شاملة، 2026-12-30)
### عام
- حالة أدوات x في ذاكرة جلسة MCP فقط: لا حفظ/تحميل دائم، مشروع و
  timeline جلسة واحد، إغلاق الخادم يفقد meshes/actions/characters/
  sims/production/assets. scene_x JSON وحده المحفوظ.
- الوحدات x مستقلة برياضياتها (تكرار Vec3/Mat4) وغير مدمجة مباشرة مع
  mesh/scene الأصليين؛ الجسر MCP فقط. لا CLI لها، لا GUI، لا GPU.
- لا صوت توليدي/مزامنة صوت ذكية؛ SRT من نص timeline فقط.
### model_x / mesh_op
- **boolean_union تقريبي: لصق قشرتين بلا تقاطعات ولا حذف وجوه داخلية —
  ليس CSG**، والحجم الموقّع صحيح فقط للمنفصلة.
- mesh مثلثات فقط (لا half-edge/n-gons/creases/مواد per-face)، UV
  per-vertex planar/box فقط (لا unwrap/packing)، مواد وصفية لا تُسامَل.
- extrude/inset/bevel على مثلث واحد (bevel chamfer مبسط لا edge bevel)،
  subdivide midpoint بلا تنعيم، mirror بلا weld، solidify قد يتقاطع ذاتيًا،
  decimate انهيار حافة ساذج بلا QEM وقد يكسر manifold.
- sculpt يحرّك رؤوسًا موجودة فقط (لا dynamic topology)، تماثل حول مستويات
  إحداثية عبر الأصل فقط. تحقق watertight/manifold تقريبي (لا كشف
  self-intersection/bow-tie). OBJ يتجاهل normals/groups/.mtl؛ STL يفقد UV/مواد.
### anim_x / anim_op
- قنوات scalar فقط (لا quaternion/slerp — في rig)، تثبيت خارج نطاق
  المفاتيح، مرآة heuristic أسماء، كشف انزلاق/اختراق Heuristic لا Proven،
  contact_sheet بيانات لا صورة، لا صيغة ملف/رندر/IK في الوحدة.
### character_x / character_op
- شخصية مدمجة واحدة stylised فقط؛ لا استيراد شخصية/rig خارجي، retarget
  عبر MCP على هيكلها، لا شعر/قماش/dual-quaternion، وجه غير واقعي،
  لا ضمان خلو التشوه من العيوب في كل وضعية.
### sim_x / sim_op
- rigid انتقالي فقط: AABB لا يدور، لا عزم/قصور/CCD (اختراق سريع ممكن)/
  نوم/مفاصل عدا rod/rope، أكوام عالية تهتز. cloth بلا self-collision/
  سماكة، رياح منتظمة. جسيمات بلا تفاعل/سوائل. terrain heightfield بلا
  erosion/كهوف، scatter تقريب أقراص 2D. comp: box blur ينزف عبر alpha،
  glare تقريبي، لا إدارة ألوان، alpha_over غير معروض MCP. DOF حساب
  blur-circle لا blur صورة. حدود MCP: خطوات ≤10,000، dt في (0,1]،
  مواضع الرد ≤200.
### production_x / production_*
- التجميع من أول مسار فيديو غير مكتوم فقط (لا multi-track compositing)،
  فجوات سوداء، crossfade يجمّد آخر فريم. execute متزامن يحجب MCP وبلا
  إلغاء أثناء التشغيل، ويعتمد ffmpeg/ffprobe خارجيين. مكتبة الأصول بلا
  hashing/تحقق مسارات، وفحص التراخيص قواعد جدول صغير لا رأي قانوني.
  job queue تعاونية بلا خيوط؛ self-correction بسقف 16 محاولة.
### MCP/أمن
- `--root` اختياري والافتراضي غير مقيد ⚠️؛ execute سطح تنفيذ عمليات —
  راجع plan قبل تنفيذ timeline غير موثوق. PNG decoder ‏8-bit غير متداخل؛
  التقاط مربع 128–2048. anim.json CLI فقط.
- اختبارات Phase 9: workspace كامل ببروفايل ci ‏1333 ناجحًا/2 فاشل
  (ميزانيتا زمن أداء؛ واحدة نجحت منفردة، وsculta-cad ‏91.83ms مقابل
  50ms على CPU مقيد)؛ تشغيل `--release` الكامل لم يكتمل تجميعه بسقف
  25 دقيقة — التفاصيل في TESTING.md.
