# Dependency Registry

> حالة التوثيق (Phase 9، 2026-12-30): ✅ منفذ ومختبَر · 🟡 جزئي/منفذ بحدود صريحة أو غير مختبَر حيًا · 📋 مخطط فقط، غير موجود. لا ادعاء بلا دليل: الأرقام من تشغيلات مذكورة في TESTING.md.
> المصدر: فورك `this repository` (Sculta v0.6.0 MIT + إضافات الأنيميشن). الأرقام في `TESTING.md`.


من Cargo.lock (27 حزمة: 10 داخلية + 17 خارجية). الترخيص مُتحقق من
`license` في Cargo.toml للحزمة المحلية في ~/.cargo/registry حيث وُجدت.

| الحزمة | الإصدار | الدور | الترخيص |
|---|---|---|---|
| serde / serde_core / serde_derive | 1.0.229 | تسلسل (anim JSON وغيره) | MIT OR Apache-2.0 ✅ |
| serde_json | 1.0.157 | JSON | MIT OR Apache-2.0 ✅ |
| smallvec | 1.16.6 | متجهات صغيرة | MIT OR Apache-2.0 ✅ |
| thiserror / thiserror-impl | 2.0.21 | أخطاء | MIT OR Apache-2.0 ✅ |
| itoa | 1.0.19 | (transitive) | MIT OR Apache-2.0 ✅ |
| memchr | 2.8.3 | (transitive) | Unlicense OR MIT ✅ |
| zmij | 1.0.23 | (transitive) | MIT ✅ |
| syn | 3.0.10 | proc-macro (build) | MIT OR Apache-2.0 ✅ |
| quote | 1.0.47 | proc-macro (build) | MIT OR Apache-2.0 ✅ |
| proc-macro2 | 1.0.107 | proc-macro (build) | MIT OR Apache-2.0 ✅ |
| unicode-ident | 1.0.27 | proc-macro (build) | (MIT OR Apache-2.0) AND Unicode-3.0 ✅ |
| cc | 1.13.0 | build اختياري لميزة jpeg فقط | غير مُتحقق (غير موجود محليًا) |
| find-msvc-tools | 0.1.17 | transitive لـ cc | غير مُتحقق |
| shlex | 2.0.1 | transitive لـ cc | غير مُتحقق |

ملاحظات: لا تبعيات GPU/شبكة/قواعد بيانات. ميزة `jpeg` اختيارية وتسحب cc
(كود C في render/jpeg.c) — البناء الافتراضي بدونها. أي تبعية جديدة في
SCULTA X تُسجَّل هنا قبل الدمج مع ترخيصها ومبررها.

## تحديث Phase 3–9
الوحدات الخمس الجديدة (`model_x/anim_x/character_x/sim_x/production_x`)
و`x_tools.rs` **std-only**: لم تُضف أي حزمة خارجية جديدة إلى Cargo.lock
في Phase 3–8 (الوحدات تُصرّح بذلك في ترويساتها). اعتماد تشغيلي خارجي
واحد جديد: `ffmpeg`/`ffprobe` من نظام التشغيل لتنفيذ
`production_export execute` في طبقة MCP فقط (خطة التصدير نفسها بيانات)؛
غيابهما يفشل التنفيذ لا التخطيط. ترخيص ffmpeg يتبع بناء التوزيعة —
يُتحقق منه قبل أي توزيع عام 📋.
