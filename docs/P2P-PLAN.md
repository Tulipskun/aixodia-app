# แผน: ลบระบบ chat → เชื่อมต่อ P2P (มือถือ ↔ engine โดยตรง)

**อัปเดต:** 2026-12-09 (session ต่อจาก context เดิม)
**ขอบเขตที่เลือก:** ลบเฉพาะ LLM chat · P2P มือถือ ↔ engine โดยตรง · WebRTC DataChannel · ไม่มี tunnel fallback
**คำสั่งล่าสุดของผู้ใช้:** «เว็บยังไม่ต้องทำ เอาแค่ engine กับ app» → โฟกัส **engine + app** เท่านั้น (web/workers ไม่แตะเพิ่ม)
**อ้างอิงมาตรฐาน:** `aixodia-engine/AGENTS.md`, `aixodia-app/AGENTS.md` (ห้ามเพิ่ม dependency เอง, ห้าม legacy fallback, อ่านไฟล์เต็มก่อนแก้, Commit → Push → Deploy → Release)

---

## 0. สถานะปัจจุบัน (ต้องอ่านก่อน)

| Repo | commit | push | CI / ปหมายเหตุ |
|---|---|---|---|
| `aixodia-engine` | `305eab6` p2p: replace chat and the tunnel… | ✅ ตรง remote | **Release ✅** (publish `engine-latest` amd64+arm64) / CI ❌ เฉพาะ test เก่า `aixodia-wayland` (`aboutblank` vs `ABOUTBLANK`) — ไม่เกี่ยวกับ P2P |
| `aixodia-web` | `6da0c90` p2p: drop chat and add a WebRTC DataChannel transport | ✅ ตรง remote | ✅ build + 49 tests + Pages deploy — **ผู้ใช้บอกไม่ต้องแตะเพิ่ม** |
| `aixodia-workers` | `3ccd110` ci: restore matrix indentation… | ✅ ตรง remote | ✅ (signaling Worker + migration `007_signaling.sql` อยู่ใน repo แล้ว) |
| `aixodia-app` | `5af66af` fix: prevent duplicate provider ids | ✅ ตรง remote | **ยังไม่ได้แตะเลย** — ค้างอยู่ที่เฟส 4 |

**ข้อเท็จจริงที่ตรวจพบใน session นี้ (สำคัญ):**
1. ติดตั้ง **Java 17** (`/root/.sdkman/candidates/java/17.0.13-tem`) + **Android SDK** (`/opt/android-sdk`: platform 35, build-tools 35.0.0, platform-tools) สำเร็จ → `./gradlew :app:compileDebugKotlin` **ผ่าน (baseline)** ⇒ ข้อจำกัดเดิม «ไม่มี SDK» หมดไปแล้ว
2. `local.properties` (`sdk.dir=/opt/android-sdk`) ถูกสร้าง แต่ **อยู่ใน `.gitignore`** → ไม่ commit
3. ถึงแม้ commit engine จะบอกว่า «replace the tunnel» แต่ `main.rs` **ยังรัน `cloudflared Keeper` + axum HTTP server อยู่** (line 386–427, `listen()` bind `127.0.0.1:8787`) → แอปยังคุย HTTP/WebSocket ผ่าน tunnel ได้เหมือนเดิม
4. chat ถูกลบออกจาก engine จริง: `gateway.rs`/`api.rs` เหลือแค่ `/healthz`, `/restart`, `/api/files/*`, `/api/logs`, `/api/backup/*`, `/api/settings` + screen/terminal/relay/update/devices
5. P2P engine เปิด 4 DataChannel: `rpc`, `term`, `screen` (lossy), `files` — วิ่งบน relay `Session` ตัวเดิม (ตัด chat ออกแล้ว)

**งานที่เหลือจริง:** เฟส 4 — **แอป Android เท่านั้น** (engine/web/workers เสร็จและ push แล้ว)

---

## 1. สถาปัตยกรรมเดิม (ก่อนเปลี่ยน — เก็บไว้เป็น referrence)

```
มือถือ / เบราว์เซอร์
   │  HTTPS / WSS
   ▼
Cloudflare Access → engine-gateway Worker → Cloudflare Named Tunnel (cloudflared)
   ▼
engine 127.0.0.1:8787 (axum)
```
ทุกไบต์วิ่งผ่านตัวกลาง engine ไม่เคยเปิดพอร์ตสู่ภายนอก

### 1.1 ระบบ auth เดิม (4 ชั้น)
Cloudflare Access JWT (web) · Worker token (device flow) · `CF_TOKEN` (ภายใน) · one-shot ticket (socket dial)
**ปัญหา:** ทั้ง 4 ชั้นพึ่ง Cloudflare → ต้องออกแบบ identity ใหม่สำหรับ P2P

### 1.2 chat (ถูกลบแล้ว)
`aixodia-provider`, `aixodia-session`, `aixodia-run`, `aixodia-tools`, `aixodia-goals`, `aixodia-config`, `aixodia-imageprep` + `aixodia-io/chat.rs` ฯลฯ — ลบไปแล้วใน commit `305eab6` (~13,000+ บรรทัด Rust)

### 1.3 ส่วนที่เก็บ (ต้องให้บริการต่อผ่าน P2P)
`screen` · `terminal` · `files` (root-capable) · `logs` · `backup` · `devices`/MCP · `selfupdate` · `auth` · `wayland`

---

## 2. โปรโตคอล P2P ที่ engine ใช้อยู่ (ต้อง make แอปให้ตรง)

### 2.1 Signaling (Workers D1 เป็น mailbox — ส่งแค่ SDP/ICE)
```
POST /signal     body: { to, from, kind, payload }   → ใส่ข้อความใน inbox
GET  /signal?to=...                                  → drain inbox (array, oldest first)
```
`kind`: `offer` · `answer` · `ice_candidate` · `challenge` · `proof` · `bye` (snake_case)
inbox = **base64 Ed25519 public key** ของแต่ละฝั่ง

### 2.2 Handshake (phone = **offerer**, engine = **answerer**)
```
phone                                        engine
  │  1. create 4 DataChannels + createOffer()
  │  2. รอ ICE gathering complete (non-trickle)
  │  ── POST offer (to=engine_inbox) ────────►  poll inbox ทุก 300ms
  │  ◄── challenge (nonce=base64 32 bytes) ──  gate: โจทก์ต้องอยู่ใน allowlist
  │  3. sign(context || nonce) ด้วย Ed25519
  │  ── POST proof {public_key, nonce, signature} ──►  verify(allowlist, nonce, sig)
  │  ◄── answer (SDP พร้อม candidates) ──────  สร้าง PeerConnection แบบ answer
  │  4. setRemoteDescription(answer)
  │  5. channels เปิด → ส่ง frame ได้เลย
```
`SIGNING_CONTEXT = "aixodia-p2p-pairing-v1"` (bytes) ต่อท้ายด้วย **raw nonce bytes** ก่อนเซ็น
`SAS` = 6 หลักจาก `SHA256(context || min(keyA,keyB) || max(keyA,keyB) || nonce)` → `% 1_000_000` (สองฝั่งเท่ากันเสมอ)

### 2.3 DataChannels
| label | reliability | ใช้กับ |
|---|---|---|
| `rpc` | ordered, reliable | HTTP-like request/reply ผ่าน relay (`m/p/h/b` envelope) |
| `term` | ordered, reliable | pty binary (`0x02` + sid 2 bytes) + `ctl`/`term` JSON |
| `screen` | **unordered, maxRetransmits=0** | เฟรม JPEG/H264 — เฟรมเก่าไม่มีค่า |
| `files` | ordered, reliable | upload/download |

### 2.4 RPC frame (relay → internal axum router)
request: `{"ch":"rpc","rid":"…","m":"GET","p":"/api/...","h":{...},"b":"<base64>"}`
reply:   `{"ch":"rpc","rid":"…","s":200,"h":{...},"b":"<base64>","e":"…"?}`

อ้างอิงโค้ดจริง: `aixodia-engine/crates/aixodia-p2p/src/{signaling,pairing,peer,mux,gate}.rs`, `aixodia-engine/crates/aixodia-engine/src/p2p_service.rs`, `aixodia-engine/crates/aixodia-relay/src/lib.rs`
ตัวอย่างฝั่ง client ที่เขียนแล้ว: `aixodia-web/src/p2p-core.js`, `aixodia-web/src/p2p.ts`

### 2.5 NAT
default ICE = Google STUN (`stun:stun.l.google.com:19302`) · TURN ตั้งค่าได้ผ่าน `AIXODIA_P2P_ICE_SERVERS` · **ไม่มี tunnel fallback** (ตัดสินใจแล้ว)

---

## 3. แผนเฟส 4: แก้แอป Android (งานที่เหลือ)

### 3.1 ปัญหาหลักที่ต้องแก้ (จากการอ่านโค้ดจริง)
- `ChatScreen.kt` (1,404 บรรทัด) **เป็น host ของ terminal/screen/files/settings/backup** — ไม่ใช่แค่หน้าแชท → ลบทั้งไฟล์จะพัง pane อื่น
- `ChatViewModel.kt` (2,189), `ChatRepository.kt` (1,115), `HistoryApi.kt` (1,642), `RunSocket.kt` (727), `TerminalSocket.kt` (1,277), `ScreenSocket.kt` (838) — chat ฝังใน state/repo มาก
- ทุกอย่างคุยผ่าน `OkHttp`/`OkHttp WebSocket` → ต้องเปลี่ยนเป็น `org.webrtc` DataChannel
- `MainActivity.kt` ส่ง `c.repo`, `c.chat` เข้า `ChatScreen`; `Nav.kt` มี `Place.Chat` เป็นศูนย์กลาง

### 3.2 ทางเลือกที่แจ้งผู้ใช้แล้ว (ยังไม่ได้คำตอบ — ผู้ใช้ปฏิเสธคำถาม)
| ทางเลือก | เนื้อหา | ความเสี่ยง |
|---|---|---|
| **1 (แนะนำ ตามเป้าหมายเดิม «ทำเลยมั้งหมด»)** | เพิ่ม `org.webrtc`, เขียน signaling + pairing + เปลี่ยน terminal/screen/files ไปบน DataChannel ทั้งหมด | งานใหญ่ (~หลายสิบไฟล์) ทดสอบ end-to-end กับ engine จริงไม่ได้ใน sandbox |
| 2 | ลบ chat อย่างเดียว ก่อน ใช้ HTTP เดิมผ่าน tunnel | ปลอดภัย build/test ผ่านแน่นอน แต่ยังไม่ใช่ P2P |
| 3 | แค่ซ่อนหน้า chat | เร็วสุด แต่โค้ด chat ตกค้าง |

**การตัดสินใจ:** รอผู้ใช้ยืนยัน ถ้าไม่ตอบ → เดินหน้าตาม **ทางเลือก 1** ตามคำสั่งเดิม

### 3.3 ลำดับงาน (ทางเลือก 1)
1. **เพิ่ม dependency** `org.webrtc:webrtc` ใน `app/build.gradle.kts` (ต้องได้รับอนุมัติ — `AGENTS.md` ข้อ 3)
2. **สร้างแพ็กเกจ `data/p2p/`**:
   - `SignalingClient.kt` — OkHttp เรียก `/signal` (signaling เป็น HTTP ธรรมดา)
   - `Identity.kt` — Ed25519 keypair ใน Android Keystore (base64 public key = inbox)
   - `Pairing.kt` — `sign(context||nonce)`, SAS, proof JSON
   - `P2PTransport.kt` — `RTCPeerConnection`, 4 DataChannel, ตาม handshake §2.2
   - `P2PRpc.kt` — ส่ง/รับ RPC frame ตาม §2.4 ให้ `HistoryApi`/`FilesApi` เรียกแทน OkHttp
3. **รื้อ chat ออกจาก UI**:
   - `ChatScreen` → แยก pane host ใหม่ (`EngineScreen`) ที่ถือ terminal/screen/files โดยไม่มี composer/thread/model picker
   - ลบ `ChatViewModel`, `ui/chat/*`, `ui/display/*` (chat-specific), `ui/sessions/*` (chat sessions)
   - ลบ `ChatRepository`, `ChatTransport`, `RunSocket`, `RunFrames`, `ChatModels`, D1 chat models
   - ปรับ `Nav.kt`: เอา `Place.Chat` ออก ให้การ์ด engine เปิด `Terminal`/`Screen`/`Files` ได้โดยตรง
   - ปรับ `MainActivity.kt`, `AixodiaApp.kt` (container) ให้ไม่สร้าง `repo`/`chat`
4. **เปลี่ยน socket**:
   - `TerminalSocket` → ctl/term frame บน `term` DataChannel (ยังใช้ `TerminalEmulator` เดิมได้)
   - `ScreenSocket` → เฟรมบน `screen` DataChannel (lossy)
   - `FilesApi`/`HistoryApi` → เรียกผ่าน `rpc` DataChannel
5. **settings**: เก็บ signaling URL + TURN (แก้ `SettingsStore.kt`) · pairing UI แสดง SAS
6. **ทดสอบ**: `./gradlew :app:compileDebugKotlin` + `:app:testDebugUnitTest` → แก้/ลบ test ของ chat ที่ไม่มีอีกต่อไป
7. **Commit → Push** → GitHub Actions `release.yml` build+sign+publish APK เอง

### 3.4 ไฟล์ที่คาดว่าจะต้องแตะ (จากการสำรวจ)
`app/build.gradle.kts` · `AndroidManifest.xml` (ถ้าเพิ่ม permission) · `MainActivity.kt` · `AixodiaApp.kt` · `Nav.kt` · `EnginesScreen.kt` · `ui/chat/*` · `ui/display/*` · `ui/sessions/*` · `SettingsStore.kt` · `data/remote/{ChatTransport,RunSocket,TerminalSocket,ScreenSocket,FilesApi,HistoryApi}.kt` · `data/repo/ChatRepository.kt` · `data/model/ChatModels.kt` · `data/local/AppDatabase.kt` + ไฟล์ test ที่เกี่ยวข้อง

---

## 4. ความเสี่ยง

| ความเสี่ยง | ระดับ | การจัดการ |
|---|---|---|
| file APIสิทธิ์ root เปิดสู่อินเทอร์เน็ต | 🔴 สูงมาก | บังคับ pairing + allowlist + ทดสอบ penetration |
| symmetric NAT ตรงไม่ได้ | 🟠 กลาง | ตั้ง TURN (fail-hard ไม่ fallback) |
| แอปเปลี่ยน transport ทั้งระบบ | 🟠 กลาง | ทำเฟสเดียวแยกจาก engine; compile+test ทุกขั้น |
| `org.webrtc` เป็น dependency ใหม่ | 🟠 กลาง | ต้องอนุมัติก่อน (`AGENTS.md` ข้อ 3) |
| engine ยังรัน tunnel อยู่ | 🟡 ต่ำ | data path หลักเป็น P2P; tunnel เหลือแค่ publish URL — แจ้งผู้ใช้แล้ว |
| CI engine ❌ test เก่า | 🟡 ต่ำ | ไม่เกี่ยวกับงานนี้ (pre-existing) |
| ข้อมูลแชทใน D1 | 🟡 ต่ำ | เก็บไว้เฉย ๆ ไม่ลบ (ตามที่ตกลง) |

---

## 5. สิ่งที่ต้องตัดสินใจ / ถามผู้ใช้
1. **ทางเลือกแอป** (§3.2) — 1 (P2P เต็ม) / 2 (ลบ chat ก่อน) / 3 (แค่ซ่อนหน้า)
2. **อนุมัติ dependency** `org.webrtc` (ถ้าเลือกทางเลือก 1)
3. **deploy จริง**: signaling Worker + `007_signaling.sql` ยังไม่ยืนยันจาก CI (CI workers เป็นแค่ test) · ตั้ง `AIXODIA_P2P_SIGNAL_URL` + TURN บน engine · ทดสอบ browser ↔ engine จริง
4. **revoke GitHub token** ใน `~/.config/gh/hosts.yml` หลังใช้งานเสร็จ
