# Testing

> حالة التوثيق (Phase 9، 2026-12-30): ✅ منفذ ومختبَر · 🟡 جزئي/منفذ بحدود صريحة أو غير مختبَر حيًا · 📋 مخطط فقط، غير موجود. لا ادعاء بلا دليل: الأرقام من تشغيلات مذكورة في TESTING.md.
> المصدر: فورك `this repository` (Sculta v0.6.0 MIT + إضافات الأنيميشن). الأرقام في `TESTING.md`.


## موجود في المستودع
- 1,335 دالة `#[test]` داخل crates (عدّ فعلي Phase 9)؛ شُغّلت كلها
  ببروفايل ci أدناه: 1333 ناجحًا + 2 فاشل أداء = 1335.
- 94 ملف `tests/*.tear.ts` + e2e Python (tier1–4) + اختبارات تكامل لكل crate.
- clippy lints صارمة في workspace (unwrap_used warn وغيرها).

## ما اختُبر يدويًا في هذا الـ Audit ✅
--help/--version/spec/doctor، eval مشهدين (بسيط+flange+مشهد anim ‏61 جزءًا)،
lint --json، inspect GLB، تصدير 7 صيغ، خطآن (exit 3 و1)، anim ‏16 فريمًا
بإعدادين. التفاصيل والأرقام في AUDIT-BASELINE.

## اختبارات الدمج ✅ (2026-12-30)
- `cargo test --release -p sculta-core --lib -- rig:: scene_x:: anim::`
  ‏= **39 ناجحًا، 0 فاشل**.
- اختبارات MCP: **29+2 ناجحة**.
- stdio فعلي لـ MCP: 8 زوايا 512px بأحجام 7–32KB،
  multiview sheet ‏1556×820، visual_compare تغير 25.29%.

## فجوات (قبل Phase 9، حدّثها قسم Phase 9 أدناه) 📋
لا تغطية مقاسة، لا اختبار حي لـ server/WASM،
ولا اختبار أداء انحداري مربوط بالـ baseline بعد.

## Phase 9: تشغيل workspace كامل (2026-12-30) ✅/🟡
- `cargo test --release --workspace`: حاول بسقف 25 دقيقة ولم يكتمل —
  profile release ‏(opt-level 3 + thin LTO + codegen-units=1) على CPU
  مقيد (1.5 نواة مشتركة) لم ينتهِ من تجميع sculta-core وحده حتى في
  محاولة منفصلة بسقف 18 دقيقة. لا نتيجة اختبار منه، ولا ادعاء غير ذلك.
- البديل العملي الأكبر: `cargo test --profile ci --workspace
  --no-fail-fast` (profile ci يرث release: opt-level 3، لكن lto=false
  وcodegen-units=16) — اكتمل في ~19.7 دقيقة:
  **1333 ناجحًا، 2 فاشل، 0 متجاهل** (كل crates العشرة).
  السجل: `local CI log (not included)`.
- الفاشلان كلاهما ميزانية زمن أداء، لا كسر وظيفي ولا من دمج Phase 3–8:
  1. `rfc_013_50k_triangle_performance_budget` (sculta-cad، لم تمسه
     إضافات SCULTA X): ‏171.81ms في التشغيل الكامل و91.83ms عند إعادة
     تشغيله وحده، والميزانية 50ms — فشل أداء على هذا الـCPU المقيد
     وبروفايل ci؛ غير مُتحقق إن كان ينجح ببروفايل release/جهاز أسرع.
  2. `overlap_check_is_near_linear_on_thousands_of_shells`
     (sculta-core/tests/issue_regressions): ‏1.21s تحت حمل التشغيل
     المتوازي (الحد 1.0s)، و**نجح عند إعادة تشغيله وحده: 0.483s**.
- ضمن الناجح: وحدات Phase 3–7 ‏97 اختبارًا وMCP ‏35+2 (أيضًا في
  التشغيل الكامل)، وجلسة stdio فعلية سابقة 34 استدعاءً (MCP_API).
- فجوات باقية 📋: لا تشغيل release كامل مكتمل، لا تغطية مقاسة، لا
  اختبار حي server/WASM/JS، اختبارات tear/e2e Python لم تُشغَّل هنا،
  وميزانيتا الأداء أعلاه تحتاجان جهازًا/بروفايل الإصدار للحسم.
