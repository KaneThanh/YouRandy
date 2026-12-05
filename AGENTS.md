# AGENTS.md

YouRandy là app nghe nhạc trên PC. Người dùng dán link hoặc ID playlist YouTube, chọn bài mở đầu nếu muốn, rồi nghe một hàng đợi đã trộn. RAM và CPU khi nghe nền là ưu tiên hàng đầu. Hướng dẫn này áp dụng cho toàn kho.

Đọc [đặc tả hệ thống](docs/superpowers/specs/2026-12-05-yourandy-design.md) trước khi sửa hành vi. Đặc tả đánh dấu riêng các lựa chọn kỹ thuật đang đề xuất.

## Yêu cầu sản phẩm phải giữ

- Nhận nhiều playlist công khai hoặc không công khai có link, mở được khi đăng xuất. Đọc hết danh sách bài của **mọi** playlist đã chọn trước khi tạo hàng đợi mới.
- Cho phép chọn từ 0 đến nhiều bài mở đầu theo thứ tự người dùng chọn. Trộn phần còn lại. Mặc định tăng cơ hội xuất hiện sớm cho bài ít nghe qua các phiên.
- Lưu hàng đợi đã tạo. Resume phải khôi phục thứ tự, bài và vị trí phát. Next/Back từ giao diện, bàn phím media và tai nghe phải điều khiển cùng một phiên, kể cả khi đóng cửa sổ.
- Ưu tiên chất lượng âm thanh tốt nhất có thể truy cập. Với các bản có tiếng tương đương, ưu tiên luồng chỉ có tiếng, tiếp đến là bản có hình nhẹ nhất. Tránh mã hóa lại khi phát.
- Đóng cửa sổ phải tiếp tục phát nền, không cần cửa sổ video nổi. Hướng đến nghe nhạc không bị quảng cáo của nền tảng ngắt quãng trên tài khoản không có Premium. Nêu đúng giới hạn của nguồn phát.
- Đo RAM và CPU của **toàn bộ cây tiến trình** trước khi kết luận một thay đổi giúp app nhẹ hơn.

## Cách làm việc

- Đọc phần liên quan và nêu giả định ảnh hưởng đến người dùng. Nếu hai cách hiểu dẫn đến hành vi khác nhau đáng kể mà đặc tả chưa giải quyết, hỏi một câu cụ thể.
- Chọn thay đổi nhỏ nhất đáp ứng yêu cầu. Giữ phong cách hiện có. Tránh thêm tính năng dự phòng, tầng trừu tượng dùng một lần hoặc sửa các phần lân cận ngoài phạm vi.
- Đặt tiêu chí thành công có thể kiểm tra trước khi sửa. Với lỗi, tái hiện được trước khi sửa. Chạy kiểm tra phù hợp và báo kết quả thực tế, kể cả phần chưa kiểm tra.
- Khi có mã nguồn, ghi lệnh build/test đã chạy thành công vào đây. Hiện kho đang ở giai đoạn đặc tả.

## Graphify

Khi người dùng gõ `/graphify`, đọc và dùng skill `graphify` đã cài trước mọi thao tác khác.
