# CPU Rendering

> حالة التوثيق (Phase 9، 2026-12-30): ✅ منفذ ومختبَر · 🟡 جزئي/منفذ بحدود صريحة أو غير مختبَر حيًا · 📋 مخطط فقط، غير موجود. لا ادعاء بلا دليل: الأرقام من تشغيلات مذكورة في TESTING.md.
> المصدر: فورك `this repository` (Sculta v0.6.0 MIT + إضافات الأنيميشن). الأرقام في `TESTING.md`.


راسترايزر برمجي خالص في `sculta-core/src/render.rs` (9,905 أسطر) + render/
(camera, projection, blend, checksum SIMD, jpeg اختياري). لا GPU إطلاقًا ✅.

## قدرات ✅/🟡
- ✅ PBR ‏(GGX) + إضاءة ثلاثية ملونة + بيئة softbox إجرائية + ACES + exposure.
- ✅ خلفية gradient قابلة للضبط، bloom ربع-دقة، vignette، ظل تماس أرضي
  للكاميرا الحرة، لون/إطفاء feature edges، AA ‏2× supersampling.
- ✅ شفافية/زجاج: alpha blending خلفي-أمامي (لا refraction 📋).
- 🟡 أوضاع section/wire/scale، blueprint SVG/PDF، JPEG (ميزة اختيارية بـ cc).
- سقف 2048px/ضلع؛ AA يرندر داخليًا بالضعف.

## أرقام ✅ (AUDIT-BASELINE)
quad 1024: ‏~15ms · مع AA ‏~70ms وRAM ‏38MB · فريم anim ‏1080×1920 AA:
380ms wall بـ jobs=4. التوازي على مستوى الفريمات في anim، لا داخل الفريم الواحد 🟡.

## تحديث Phase 6/8: راسترايزرات مساعدة 🟡
إضافة إلى الرندر الرئيسي: `mesh_inspect render` يرندر mesh من `model_x`
بـ CPU painter rasterizer (منظر أمامي PNG كمحتوى صورة MCP)، و
`character_op deform`/`character_face render` يرندران الشخصية المشوّهة
(كامل/قصّ رأس) PNG فعليًا، و`sim_environment comp` يركّب على PNGs حقيقية
(decode عبر visual.rs) ويعيد PNG. هذه مسارات فحص سريعة لا بديل عن رندر
المشهد الرئيسي (لا PBR كامل فيها 🟡). لا GPU في أي مسار ✅.
