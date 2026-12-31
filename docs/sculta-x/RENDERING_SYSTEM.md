# Rendering System

> حالة التوثيق (Phase 9، 2026-12-30): ✅ منفذ ومختبَر · 🟡 جزئي/منفذ بحدود صريحة أو غير مختبَر حيًا · 📋 مخطط فقط، غير موجود. لا ادعاء بلا دليل: الأرقام من تشغيلات مذكورة في TESTING.md.
> المصدر: فورك `this repository` (Sculta v0.6.0 MIT + إضافات الأنيميشن). الأرقام في `TESTING.md`.


نظام واحد CPU (تفاصيله في CPU_RENDERING.md):
- مسارات: studio views (quad/front/back/right/left/top/iso) ✅، كاميرا حرة
  JSON (`--camera`) 🟡، كاميرا anim متحركة ✅، blueprint SVG ✅.
- مواد: لون sRGB→linear، metallic/roughness، emissive(+strength، مع إصلاح
  الفورك لتحويل sRGB قبل الضرب)، alpha/transmission/ior/double_sided 🟡.
- ما بعد: bloom، vignette، ظل أرضي تقريبي، AA 2× ✅.
- لا ray tracing، لا refraction، لا global illumination حقيقية، لا motion
  blur، لا depth of field 📋. الظلال screen-space تقريبية باعتراف الفورك.
- حتمية الإخراج: هدف معلن في الأصل (اختبارات same-output موجودة 🟡 لم تُشغَّل).

## تحديث Phase 6/8 🟡
- رياضيات كاميرا/إضاءة في sim_x (`sim_environment camera/lighting`):
  FOV/hyperfocal/عمق ميدان thin-lens كحساب (لا blur صورة بالعمق)،
  EV وKelvin→RGB تقريبي (Tanner Helland).
- Compositing في sim_x على RGBA ‏f32 straight-alpha: exposure/contrast/
  saturation/gamma/box blur (ينزف عبر حواف alpha — موثق)/vignette/glare
  (bright-pass+blur+add، تقريب screen-space). عبر MCP على PNGs حقيقية
  (`sim_environment comp`)؛ alpha_over غير معروض MCP 🟡.
- لا ray tracing/refraction/GI/motion blur/DOF بصري فعلي 📋 كما كان.
