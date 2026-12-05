# Versioning và phát hành bản build mới

Tài liệu này mô tả app Flock được đánh version như thế nào, cách tăng version cho một bản build mới, và quy trình phát hành cho cả 3 nền tảng.

## 1. Một nguồn version duy nhất

`package.json` là **nguồn duy nhất** của version app:

```json
{
  "name": "flock",
  "version": "0.1.0"
}
```

`src-tauri/tauri.conf.json` không giữ số version riêng, nó đọc từ `package.json`:

```json
{
  "version": "../package.json"
}
```

Nhờ vậy version trong `package.json` tự chảy vào mọi thứ Tauri sinh ra: tên file cài đặt (`.dmg`, `.msi`, `.deb`, `.AppImage`), metadata bundle (`CFBundleShortVersionString` trên macOS, `ProductVersion` của MSI/NSIS, version của gói `.deb`), và tên app trong trình quản lý ứng dụng. Tauri dùng đúng field này, không cần `--config` hay biến môi trường.

Hai file còn lại được giữ đồng bộ bởi script bump vì chúng tự báo version riêng:

| File | Field | Ai đọc |
| --- | --- | --- |
| `package.json` | `version` | npm, Tauri (qua `tauri.conf.json`), script build |
| `package-lock.json` | `version`, `packages[""].version` | `npm ci`, `npm install` |
| `src-tauri/tauri.conf.json` | `version` (đường dẫn tới `package.json`) | Tauri bundler |
| `src-tauri/Cargo.toml` | `[package] version` | `cargo`, `cargo metadata` |
| `src-tauri/Cargo.lock` | `[[package]] name = "flock"` → `version` | `cargo` (khoá lại version của crate) |

Version dùng **semver** `MAJOR.MINOR.PATCH`:

- `MAJOR` — thay đổi phá vỡ tương thích: đổi định dạng `settings.json`/`todos.json` mà bản cũ không đọc được, bỏ một command/API.
- `MINOR` — thêm tính năng tương thích ngược: skin mới, chế độ hiển thị mới, mục tray mới.
- `PATCH` — sửa lỗi, chỉnh giao diện, cập nhật dependency không đổi hành vi.

Trước `1.0.0` (hiện tại) app vẫn đang ở giai đoạn đầu; vẫn nên tăng `MINOR` cho tính năng và `PATCH` cho bản sửa lỗi để hai bản build khác nhau luôn có số khác nhau.

## 2. Tăng version

```bash
npm run version:patch     # 0.1.0 -> 0.1.1  (sửa lỗi)
npm run version:minor     # 0.1.0 -> 0.2.0  (tính năng mới)
npm run version:major     # 0.1.0 -> 1.0.0  (thay đổi phá vỡ tương thích)

npm run version:set -- 1.2.0        # đặt số cụ thể
npm run version:set -- 1.3.0-beta.1 # tiền phát hành (pre-release)
npm run version:show                # in version hiện tại
```

Mỗi lệnh ghi lại đúng những file cần đổi, in ra `0.1.0 -> 0.1.1` kèm danh sách file đã cập nhật, và không làm gì nếu version không đổi. Script **không** commit, không tag, không push — bạn tự quyết định khi nào làm việc đó.

Script (`scripts/version.mjs`) chỉ sửa số version, không sửa gì khác; nếu một file không tìm thấy field cần sửa (ví dụ `[package] version` trong `Cargo.toml`) nó dừng và báo lỗi thay vì build ra bản thiếu version.

## 3. Build bản mới

Build luôn dùng version hiện tại trong `package.json`:

```bash
npm run build:macos     # .app + .dmg   -> src-tauri/target/release/bundle/{macos,dmg}
# bản Mac Intel, build từ máy Apple Silicon:
#   rustup target add x86_64-apple-darwin
#   npm run build:macos -- --target x86_64-apple-darwin
#   -> src-tauri/target/x86_64-apple-darwin/release/bundle/{macos,dmg}
npm run build:windows   # .msi + .exe   -> src-tauri/target/release/bundle/{msi,nsis}
npm run build:linux     # .deb + .AppImage -> src-tauri/target/release/bundle/{deb,appimage}
```

Cả ba đều chạy `tsc --noEmit && vite build` (qua `beforeBuildCommand` của Tauri) trước khi bundle. Muốn kiểm tra version trước khi build, xem dòng `Building Flock <version>` mà `build:macos` in ra, hoặc chạy `npm run version:show`.

Panel Settings hiển thị version đang chạy ở cuối sidebar, dưới nút **Close**: `Version 0.1.0`. Số này đọc từ Tauri (`getVersion()` trong `src/SettingsApp.tsx`, tức `tauri.conf.json` → `package.json`), nên nó luôn khớp với version đã build. Ngoài ra version còn nằm trong tên file cài đặt và trong thông tin app của hệ điều hành (Finder → Get Info, Properties của `.exe`/`.msi`, `dpkg -l flock`).

## 4. Quy trình một bản phát hành

1. Kiểm tra nhánh sạch: `git status`.
2. Tăng version: `npm run version:patch` (hoặc `minor`/`major`).
3. Build: chạy workflow **Build installers** (`.github/workflows/build.yml`) trên GitHub Actions — nó build cả ba nền tảng từ cùng commit bằng chính các script `build:macos` / `build:windows` / `build:linux`, rồi upload `.dmg`, `.msi`/`.exe`, `.deb`/`.AppImage` thành artifact `flock-<version>-<platform>`. Có bốn artifact: `macOS-arm64` (Apple Silicon), `macOS-x64` (Mac Intel, cross-compile bằng `--target x86_64-apple-darwin` ngay trên runner arm64), `Windows`, `Linux`; hai file `.dmg` khác nhau ở hậu tố `_aarch64` và `_x64` nên không trùng tên trong artifact hay trong release. Workflow chạy khi bấm *Run workflow* hoặc khi push một tag `v*`. Nếu muốn build tay thì nhớ **Tauri không cross-compile**: bản macOS phải build trên macOS, bản Windows trên Windows, bản Linux trên Ubuntu.
4. Chạy checklist thủ công tương ứng trong `README.md` (mục *Manual test checklist*).
5. Commit và tag:
   ```bash
   git commit -am "chore: release v0.1.1"
   git tag v0.1.1
   git push && git push --tags
   ```
6. Bước này tự động: workflow đã tạo GitHub Release cho tag đó, tên release lấy từ version trong `package.json` (`Flock 0.1.1`), và đính sẵn `.dmg`, `.msi`, `.exe`, `.deb`, `.AppImage`. Chỉ cần kiểm tra lại release trên GitHub (workflow cũng cảnh báo nếu tag không khớp version trong `package.json`), và đặt làm pre-release nếu đó là bản thử — workflow tự bật cờ này khi version có hậu tố kiểu `-beta.1`.

Một tag = một version = một commit; không build lại cùng một số version cho hai bộ cài khác nhau, vì người dùng không phân biệt được hai bản cùng số.

## 5. Lưu ý

- **Không tự tăng version khi build.** Build lại cùng một commit phải ra cùng một số version, nếu không mỗi lần `npm run build` sẽ tạo ra một "bản mới" giả và làm bẩn working tree giữa lúc build.
- **MSI cần version số.** Bộ cài MSI dùng `major.minor.patch`; version có hậu tố tiền phát hành (`1.3.0-beta.1`) có thể bị bundler MSI từ chối. Nếu cần pre-release, build `.dmg`/`.deb`/`.AppImage` hoặc dùng `bundle > windows > wix > version` trong `tauri.conf.json`.
- **macOS bundle version.** `tauri.conf.json` dùng chính version này làm `CFBundleVersion`; nếu cần build number riêng (cho TestFlight/App Store) thì đặt `bundle > macOS > bundleVersion`. Flock chưa ký/notarize nên hiện không cần.
- **Không sửa số version bằng tay** trong `package-lock.json` hay `Cargo.toml`; chạy script để cả bốn file luôn khớp nhau.
- **Version cũ chưa migrate.** `settings.json`/`todos.json` không lưu version app, nên bản mới phải tự migrate dữ liệu cũ khi field thay đổi (xem `src-tauri/src/settings.rs`). Tài liệu này chỉ nói về số version của bản build.
