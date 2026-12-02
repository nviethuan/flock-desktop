# Application authentication và Todo API

Tài liệu này mô tả cách máy khách `application` xác thực với API của Voca Admin, cách gắn application với một user đại diện, và cách dùng các endpoint CRUD của todos dưới danh nghĩa user đó.

## 1. Xác thực bằng application

Application dùng cặp **API key + API secret**; đây không phải JWT Bearer token và không dùng cookie đăng nhập của user.

### Tạo credential

Đăng nhập bằng user có quyền `applications:create`, sau đó tạo application:

```http
POST /api/applications
Content-Type: application/json
Cookie: accessToken=<user-session>

{
  "name": "my-backend",
  "desc": "Backend service",
  "delegateUsn": "<username>",
  "policyIds": ["<policy-id>"]
}
```

`policyIds` là danh sách ID policy muốn cấp cho application. Dùng `GET /api/applications/policy-options` để lấy danh sách policy và trường `grantable`; chỉ cấp policy mà user đang gọi được phép cấp. Để application có quyền RBAC cho todo cần các policy `todos:read`, `todos:create`, `todos:update` và/hoặc `todos:delete` tương ứng.

`delegateUsn` là **username user mà application được phép thao tác thay mặt**. Field này là tuỳ chọn và chỉ áp dụng cho dữ liệu cá nhân của user (hiện là todos). User phải tồn tại và đang active. Bỏ field hoặc gửi `null` khi tạo để application không đại diện cho ai.

Gắn/đổi `delegateUsn` phải thực hiện bằng **user session** (không dùng credential của chính application). Người gọi được gắn chính mình; gắn user khác cần quyền `users:update`. Đây là chốt chặn để người chỉ có `applications:create/update` + `todos:read` không thể gắn app vào người khác để đọc todo của họ.

Tạo/sửa/rotate/xoá application đều phải dùng user session (application credential bị từ chối). PATCH/rotate/delete còn cần `applications:update`, và chỉ chủ sở hữu (`ownerUsn`) hoặc user có `users:update` mới được thực hiện. Người không sở hữu không thể rotate key của app người khác để chiếm quyền đã cấp cho app đó.

Có thể gắn/đổi/gỡ user đại diện sau khi tạo bằng `PATCH /api/applications/:id`:

```json
{ "delegateUsn": "<username>" }
```

Gửi `{"delegateUsn":null}` để gỡ. Application cũ chưa có `delegateUsn` tiếp tục hoạt động cho các API không phải dữ liệu cá nhân, nhưng không truy cập được todos cho tới khi được gắn user đại diện.

Các endpoint quản lý application:

| Method   | Endpoint                           | Quyền user            |
| -------- | ---------------------------------- | --------------------- |
| `GET`    | `/api/applications`                | `applications:read`   |
| `GET`    | `/api/applications/policy-options` | `applications:read`   |
| `POST`   | `/api/applications`                | `applications:create` |
| `PATCH`  | `/api/applications/:id`            | `applications:update` |
| `POST`   | `/api/applications/:id/rotate`     | `applications:update` |
| `DELETE` | `/api/applications/:id`            | `applications:delete` |

Tạo thành công trả về `data` và `credentials`:

```json
{
  "data": {
    "id": "<application-id>",
    "name": "my-backend",
    "status": "active",
    "permissions": ["todos:read", "todos:create"],
    "permissionCount": 2
  },
  "credentials": {
    "key": "vapp_live_...",
    "secret": "vsec_..."
  }
}
```

> **Lưu credential ngay khi nhận.** `key` và `secret` dạng rõ chỉ được trả về một lần khi tạo hoặc rotate; database chỉ lưu hash. Không ghi credential vào log, mã nguồn, client/browser, hoặc repository. Nếu thất lạc, gọi `POST /api/applications/:id/rotate` (cần user session có `applications:update`) để tạo cặp mới; cặp cũ mất hiệu lực ngay. Có thể tạm ngưng bằng `PATCH /api/applications/:id` với `{"status":"disabled"}`; xoá bằng `DELETE /api/applications/:id`. Trong hướng dẫn này, hãy dùng user session để quản lý applications. Tạo/sửa/rotate/xoá yêu cầu user session; PATCH/rotate/delete còn yêu cầu chủ sở hữu hoặc `users:update`.
>
> **Không nhúng application key/secret vào ứng dụng desktop phát cho người dùng.** Cặp credential cho phép thao tác thay mặt `delegateUsn`; ai trích xuất được secret sẽ có quyền đó. Chỉ giữ credential trong backend tin cậy, secret store phía server, và không gửi xuống client. Với app desktop, hãy để backend nắm application credential, hoặc dùng session đăng nhập của chính user.

### Gửi credential

Gửi cả hai header trên mỗi request được bảo vệ:

```http
x-api-key: <application-key>
x-api-secret: <application-secret>
```

Có thể dùng HTTP Basic thay thế, với key là username và secret là password. Đây không phải `Authorization: Bearer`; không gửi JWT user vào header này. Ví dụ curl:

```bash
curl -u "$APP_API_KEY:$APP_API_SECRET" \
  -H 'Content-Type: application/json' \
  "$API_BASE/api/<protected-route>"
```

Hoặc truyền rõ hai header:

```bash
curl \
  -H "x-api-key: $APP_API_KEY" \
  -H "x-api-secret: $APP_API_SECRET" \
  "$API_BASE/api/<protected-route>"
```

Đặt credential trong secret store phía server, ví dụ biến môi trường `APP_API_KEY` và `APP_API_SECRET`. Không gửi cặp key/secret từ frontend; mọi người dùng trình duyệt đều có thể xem lại chúng.

Middleware xác thực application, kiểm tra trạng thái `active`, rồi kiểm tra quyền RBAC đã cấp. Thiếu/sai credential trả `401`; application bị vô hiệu hoá hoặc thiếu quyền trả `403`. User role không được dùng thay cho policy của application trong request đã xác thực bằng application credential.

## 2. Application thay mặt user cho todos

Các route `/api/todos` yêu cầu resource RBAC `todos` và luôn scope dữ liệu theo một user cụ thể. Có hai cách xác thực:

- **User session**: dùng cookie đăng nhập của chính user; chủ sở hữu là username trong session.
- **Application credentials**: application phải có `delegateUsn` trỏ tới user đại diện. Mọi request todo bằng cặp key/secret của application sẽ đọc/ghi todo của user đó.

Quy tắc bảo mật:

- Application chỉ thao tác thay mặt user khi `delegateUsn` được gắn **tường minh**; không có fallback sang session, không dùng `ownerUsn` (người tạo application) làm mặc định.
- Application chưa gắn user đại diện nhận `403` khi gọi todos. User đại diện không tồn tại hoặc đã bị vô hiệu hoá cũng nhận `403`.
- RBAC vẫn kiểm tra policy của **chính application**: thiếu `todos:read/create/update/delete` tương ứng thì nhận `403`, dù user đại diện có quyền đó.
- Client **không bao giờ** gửi `userId`; server tự lấy user từ `delegateUsn` (application) hoặc session. Không có cách chọn user khác trong request.
- Update/delete vẫn lọc theo cả ID todo và user sở hữu, nên application không thể chạm todo của người khác.

Ví dụ request bằng application credentials cho todos:

```bash
curl \
  -H "x-api-key: $APP_API_KEY" \
  -H "x-api-secret: $APP_API_SECRET" \
  "$API_BASE/api/todos"
```

Application `my-backend` cần được tạo/cập nhật với `delegateUsn` của user sở hữu todo và cần policy `todos:*` phù hợp. Nếu chỉ cần đọc, cấp `todos:read`; không cấp thêm quyền ghi.

Đổi `delegateUsn` có hiệu lực cho request tiếp theo (không cần rotate key). Tuy nhiên, key/secret vẫn là credential nhạy cảm: chỉ dùng từ backend tin cậy.

## 3. Đăng nhập lấy session cookie

`POST /api/auth/login` nhận username/password và đặt cookie `accessToken` (JWT, 2 giờ) cùng `refreshToken` (httpOnly, 30 ngày). Ví dụ dùng cookie jar của curl:

```bash
export API_BASE='https://your-voca-admin.example'
export COOKIE_JAR="$(mktemp)"

curl -sS -c "$COOKIE_JAR" \
  -H 'Content-Type: application/json' \
  -d '{"username":"<username>","password":"<password>"}' \
  "$API_BASE/api/auth/login"
```

Giữ cookie jar an toàn như thông tin đăng nhập; không commit hoặc chia sẻ file này. Các ví dụ CRUD dưới đây dùng lại `-b "$COOKIE_JAR"`. Nếu access token hết hạn, middleware có thể tự làm mới phiên từ refresh cookie; session bị thu hồi hoặc không hợp lệ cần đăng nhập lại.

## 4. Todo CRUD API

Tất cả endpoint dưới đây cần quyền `todos` tương ứng và một trong hai cách xác thực: session cookie hợp lệ, hoặc Application credentials có `delegateUsn` hợp lệ:

| Method   | Endpoint         | Quyền          |
| -------- | ---------------- | -------------- |
| `GET`    | `/api/todos`     | `todos:read`   |
| `POST`   | `/api/todos`     | `todos:create` |
| `PATCH`  | `/api/todos/:id` | `todos:update` |
| `DELETE` | `/api/todos/:id` | `todos:delete` |

`id` là MongoDB ObjectId dạng 24 ký tự hex. Todo được trả theo user đang đăng nhập; todo của user khác không được tiết lộ hay sửa/xoá.

### Đọc danh sách

```bash
curl -sS -b "$COOKIE_JAR" "$API_BASE/api/todos"
```

Response có dạng:

```json
{
  "data": [
    {
      "id": "<todo-id>",
      "title": "Review release",
      "startAt": null,
      "startAfterId": null,
      "scheduleMode": "none",
      "durationSeconds": null,
      "dueAt": null,
      "isCompleted": false
    }
  ]
}
```

Danh sách được sắp xếp: chưa hoàn tất trước, sau đó theo hạn gần nhất, rồi mới nhất.

### Tạo todo

```bash
curl -sS -b "$COOKIE_JAR" \
  -H 'Content-Type: application/json' \
  -d '{"title":"Review release","scheduleMode":"none"}' \
  "$API_BASE/api/todos"
```

Body:

| Field             | Kiểu                     | Quy tắc                                                                    |
| ----------------- | ------------------------ | -------------------------------------------------------------------------- |
| `title`           | string                   | Bắt buộc, sau trim dài 1–300 ký tự.                                        |
| `startAt`         | ISO datetime hoặc `null` | Tuỳ chọn; giờ bắt đầu của todo, có thể ở quá khứ, hiện tại hoặc tương lai. |
| `startAfterId`    | ID todo hoặc `null`      | Tuỳ chọn; nối tiếp sau todo đó — `startAt` lấy bằng hạn của todo ấy.       |
| `scheduleMode`    | string                   | `none` (mặc định), `seconds`, `hms`, hoặc `at`.                            |
| `durationSeconds` | integer hoặc `null`      | Tuỳ chọn; khi có phải lớn hơn 0.                                           |
| `dueAt`           | ISO datetime hoặc `null` | Tuỳ chọn; khi có phải là thời điểm tương lai.                              |

Quy tắc lịch:

- `none`: không truyền thời lượng hoặc hạn (có thể bỏ field hoặc gửi `null`).
- `seconds`: gửi `durationSeconds` dương và `dueAt` tương lai.
- `hms`: API **không nhận chuỗi `HH:MM:SS`**; đổi thời lượng thành tổng giây rồi gửi `durationSeconds` dương và `dueAt` tương lai. Giờ có thể vượt 24; phút/giây từ 00 đến 59.
- `at`: gửi `dueAt` tương lai và không gửi thời lượng.
- `startAt`: bỏ field hoặc gửi `null` nghĩa là todo không cấu hình giờ bắt đầu. Server chỉ lưu, không tự suy ra `dueAt` (hay field nào khác); quy ước cho client: với `seconds`/`hms`, tính `dueAt = startAt + durationSeconds` khi có `startAt`, và `now + durationSeconds` khi không có. Chế độ `at` lấy hạn từ thời điểm đã chọn, không dùng `startAt` cho hạn. Luôn giữ `startAt <= dueAt`: `POST /api/todos` và `PATCH /api/todos/:id` trả `400` khi body gửi cả hai giá trị và `startAt` muộn hơn `dueAt`. Chỉ chế độ `at` vi phạm được điều này, vì chế độ thời lượng suy `dueAt` từ `startAt`. Client nên validate thêm để người dùng thấy lỗi trước khi gửi request.
- `startAfterId`: ID một todo **cùng user** mà todo này bắt đầu sau đó. Khi có giá trị, server tự tính `startAt = dueAt` của todo đứng trước và **bỏ qua `startAt` client gửi**; gửi `null` (hoặc bỏ field khi tạo) là không nối tiếp. Nhờ vậy chuỗi `A → B → C` chỉ cần sửa hạn của `A`: `startAt` của `B` rồi `C` tự cập nhật, client không phải gửi lại từng todo. Với `seconds`/`hms`, server giữ nguyên độ dài nên `dueAt` của todo nối sau = `startAt + durationSeconds`; có thể bỏ `dueAt` khi tạo/sửa todo nối tiếp (giá trị gửi lên bị bỏ qua). Chế độ `at` giữ hạn client gửi; chế độ `none` chỉ nhận `startAt` suy ra. Todo đứng trước chưa có hạn thì todo nối sau có `startAt = null` cho tới khi todo trước có hạn. Server trả `400` khi tự nối chính mình, todo đứng trước không tồn tại/không thuộc user, hoặc tạo chuỗi vòng tròn. Xoá một todo sẽ gỡ nối tiếp của các todo nối sau (`startAfterId = null`) và giữ nguyên `startAt` đã tính gần nhất. Hạn suy ra từ chuỗi có thể ở quá khứ (todo trước đã xong); chỉ hạn do client gửi mới phải ở tương lai.
- Todo `at` nối sau vừa có mốc bắt đầu suy từ todo trước vừa có hạn riêng, nên server luôn giữ `startAt <= dueAt`: nếu hạn của todo trước bị dời tới mức mốc bắt đầu vượt qua hạn riêng của một todo `at` nối sau, `PATCH` trả `400` **trước khi ghi** (nêu tên todo đó và hai mốc) và người dùng phải sửa hạn của todo `at` đó trước. Lan truyền chuỗi (cascade) cũng không bao giờ ghi `startAt` muộn hơn `dueAt`; nhánh vi phạm được giữ nguyên giá trị cũ thay vì ghi dữ liệu không hợp lệ.

Với `seconds`/`hms`, client tính `dueAt` thành thời điểm tuyệt đối theo ISO-8601, thường UTC, dựa trên thời lượng cần lưu. Mốc để cộng thời lượng là `startAt` nếu có, ngược lại là thời điểm gửi request. `dueAt` vẫn phải ở tương lai: nếu `startAt` đã ở quá khứ và thời lượng đã trôi qua, API trả `400` — hãy đổi `startAt`/thời lượng hoặc bỏ `startAt`. API kiểm tra cặp giá trị và hạn trong tương lai; nó không tự suy ra `dueAt` từ chuỗi thời lượng hay từ `startAt`.

Ví dụ thời lượng 90 phút:

```json
{
  "title": "Study",
  "scheduleMode": "hms",
  "durationSeconds": 5400,
  "dueAt": "<UTC-time-90-minutes-from-now>"
}
```

Thêm `startAt` để lưu thời điểm todo nên bắt đầu; với chế độ thời lượng, hạn được tính từ mốc này nên `dueAt` dưới đây là `startAt + 90 phút`:

```json
{
  "title": "Study",
  "startAt": "2026-12-01T09:00:00.000Z",
  "scheduleMode": "hms",
  "durationSeconds": 5400,
  "dueAt": "2026-12-01T10:30:00.000Z"
}
```

Tạo todo nối tiếp sau một todo khác: gửi `startAfterId` và bỏ `startAt` (server lấy hạn của todo đó). Với chế độ thời lượng có thể bỏ luôn `dueAt`:

```json
{
  "title": "Publish release",
  "startAfterId": "<todo-id-đứng-trước>",
  "scheduleMode": "hms",
  "durationSeconds": 1800
}
```

Chế độ `at` vẫn gửi `dueAt` như bình thường:

```json
{
  "title": "Write the release notes",
  "startAfterId": "<todo-id-đứng-trước>",
  "scheduleMode": "at",
  "dueAt": "2026-12-01T11:00:00.000Z"
}
```

### Sửa nội dung/lịch

`PATCH /api/todos/:id` để sửa tiêu đề hoặc lịch cần gửi `title` và các field lịch. Đây là payload cập nhật đầy đủ cho nội dung/lịch (không phải cập nhật một phần chỉ có `title`):

```bash
curl -sS -b "$COOKIE_JAR" \
  -X PATCH \
  -H 'Content-Type: application/json' \
  -d '{"title":"Review and publish release","scheduleMode":"none"}' \
  "$API_BASE/api/todos/<todo-id>"
```

Ngoại lệ là `startAt`: nếu body **không gửi** field này thì giờ bắt đầu đang lưu được giữ nguyên; gửi `null` để xoá. Nhờ vậy client cũ (chưa biết `startAt`) không vô tình xoá giờ bắt đầu do client khác cấu hình. Đổi lại, `startAt` bị bỏ qua sẽ không được so với `dueAt`, nên khi đổi hạn hãy gửi kèm `startAt`; nếu không, server không phát hiện được giờ bắt đầu đang lưu đã muộn hơn hạn mới. Các field còn lại (`title`, `scheduleMode`, `durationSeconds`, `dueAt`) vẫn được ghi đúng như body gửi lên — bỏ `dueAt` tương đương gửi `null` — nên hãy gửi đầy đủ.

`startAfterId` cũng theo quy tắc riêng: **bỏ field thì giữ nguyên chuỗi đang lưu** (client cũ không biết field này không làm đứt chuỗi), gửi `null` để bỏ nối tiếp, gửi ID để nối vào todo đó. Đổi `dueAt` của một todo đang có todo khác nối sau sẽ tự dịch `startAt` (và `dueAt` ở chế độ thời lượng) của cả chuỗi phía sau, nên sau khi PATCH thành công hãy tải lại danh sách thay vì PATCH từng todo nối sau. Ngoại lệ: todo `at` nối sau có hạn riêng nên nếu hạn mới làm nó bắt đầu muộn hơn hạn của chính nó, PATCH trả `400` và không đổi gì — sửa hạn của todo đó trước rồi dời lại.

Todo đã quá hạn vẫn sửa được: `PATCH` chỉ yêu cầu `dueAt` ở tương lai khi `dueAt` gửi lên khác hạn đang lưu. Gửi lại nguyên lịch cũ (kể cả hạn đã qua) để đổi `title` hay thành phần khác vẫn thành công; còn đặt hạn mới trong quá khứ vẫn trả `400`. `startAt` chỉ bị so với `dueAt` (không được muộn hơn hạn), không bắt buộc phải ở tương lai.

### Hoàn tất hoặc mở lại

Đây là payload PATCH riêng, không cần gửi `title`:

```bash
curl -sS -b "$COOKIE_JAR" \
  -X PATCH \
  -H 'Content-Type: application/json' \
  -d '{"isCompleted":true}' \
  "$API_BASE/api/todos/<todo-id>"
```

Gửi `false` để mở lại. API chỉ cập nhật khi todo có cả `_id` được yêu cầu và `userId` của session hiện tại. Payload tối giản này không đụng tới `startAt` hay phần lịch còn lại.

### Xoá todo

```bash
curl -sS -b "$COOKIE_JAR" \
  -X DELETE \
  "$API_BASE/api/todos/<todo-id>"
```

Response thành công:

```json
{ "id": "<todo-id>", "success": true }
```

## 5. Mã lỗi thường gặp

- `400`: ID/body không hợp lệ, lịch thiếu field cần thiết, `dueAt` mới hoặc vừa đổi nhưng không ở tương lai, `startAt` muộn hơn `dueAt` khi gửi cả hai, `startAfterId` không hợp lệ/không tồn tại/không thuộc user/tự nối chính mình/tạo chuỗi vòng tròn (kể cả chế độ thời lượng khi todo đứng trước chưa có hạn), hạn mới làm một todo `at` nối sau bắt đầu muộn hơn hạn riêng của nó; `delegateUsn` không tồn tại/đang bị vô hiệu hoá khi tạo hoặc cập nhật application.
- `401`: session thiếu/hết hạn/không còn hợp lệ (request không dùng application credentials).
- `403`: thiếu quyền RBAC (`todos:read/create/update/delete`); application chưa gắn `delegateUsn`; user đại diện không còn tồn tại/active; hoặc cố gắn user đại diện khác mình khi thiếu `users:update`/dùng application credential; PATCH/rotate/delete application không thuộc sở hữu khi thiếu `users:update`. Với application, policy phải được cấp trực tiếp cho application.
- `404`: không tìm thấy todo thuộc user hiện tại (session user hoặc user đại diện của application). ID của todo người khác cũng không cho phép đọc, sửa hoặc xoá.

## 6. Seed quyền

Nếu resource/policy `todos` chưa tồn tại trong MongoDB, chạy trong môi trường đúng:

```bash
npm run db:seed:rbac
```

Script thêm resource và policy `todos:read`, `todos:create`, `todos:update`, `todos:delete` cùng role Admin theo quy ước seed hiện tại. Việc seed chỉ tạo dữ liệu quyền; để một application có quyền, người tạo vẫn phải gán các policy phù hợp khi tạo/cập nhật application và gắn `delegateUsn` của user đại diện.
