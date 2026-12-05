# YouRandy — Đặc tả hệ thống nghe nhạc trên PC

**Bản 0.1 · 05/12/2026 · Dự thảo để duyệt.** Các hành vi ở mục 1 là yêu cầu của người dùng. Công nghệ, công thức, ngưỡng và phạm vi bản đầu ở các mục sau là phương án thiết kế đề xuất. Các số hiệu năng là mục tiêu để đo khi có bản chạy.

## 1. Mục đích và yêu cầu

Người nghe có nhiều playlist với hàng nghìn bài và thường chỉ nghe được một đoạn đầu của mỗi phiên. Thành công là bài cũ ít nghe vẫn có cơ hội lên đầu, kể cả khi nó nằm ở trang cuối của playlist. Ngày thêm bài và thứ tự tải trang không được làm tăng cơ hội được chọn.

| ID | Hành vi người dùng cần |
| --- | --- |
| FR-01 | Nhập link hoặc ID của một hay nhiều playlist YouTube công khai hoặc không công khai có link, mở được khi đăng xuất. Chọn các playlist muốn nghe. |
| FR-02 | Trước khi shuffle, đọc hết **danh sách bài** của tất cả playlist được chọn. Chỉ lấy dữ liệu phát của bài khi cần nghe. |
| FR-03 | Cho phép chọn 0, 1 hoặc nhiều bài mở đầu và sắp chúng theo ý muốn. Giữ nguyên đoạn đầu này, trộn các bài còn lại. Mặc định ưu tiên bài ít nghe qua các phiên. |
| FR-04 | Resume khôi phục kết quả shuffle cũ, bài hiện tại và vị trí trong bài. Next và Back dùng được trên giao diện, bàn phím media và tai nghe hỗ trợ lệnh tương ứng. |
| FR-05 | Đóng cửa sổ vẫn nghe nhạc, màn hình không còn hình của app. Mở lại điều khiển đúng phiên đang chạy. Người dùng có thao tác riêng để thoát hẳn. |
| FR-06 | Nghe chất lượng âm thanh cao nhất mà nguồn cung cấp cho người dùng không có Premium. Ưu tiên chỉ tải tiếng. Khi phải nhận cả hình, giảm phần hình đến mức thấp nhất còn giữ được chất lượng tiếng. |
| FR-07 | Mong muốn nghe liên tục, không bị quảng cáo YouTube chèn giữa buổi. Phạm vi khả thi của từng nguồn phát được nêu ở mục 5. |
| NFR-01 | Tiết kiệm RAM và CPU là ưu tiên hàng đầu, đặc biệt khi nghe nền. Đo riêng nhập danh sách, tạo hàng đợi, chuyển bài và phát ổn định. |

## 2. Phạm vi và lựa chọn nền tảng

Đề xuất bản đầu là app Windows 11 x64 dùng cho một người trên máy, phát trực tuyến và lưu lịch sử cục bộ. Playlist riêng tư, đồng bộ tài khoản, tải thư viện để nghe offline và giao diện xem video nằm ngoài phạm vi bản này. Không yêu cầu người nghe mua Premium, cài trình duyệt riêng hay cung cấp cookie.

| Phương án đã xem xét | Đánh đổi |
| --- | --- |
| Rust + giao diện Win32 + libmpv + yt-dlp | Đề xuất cho bản đầu. Win32 cho phép hủy cửa sổ và giữ bộ phát nền. libmpv giải mã tiếng ngay trong tiến trình app. Bộ lấy dữ liệu YouTube cần được kiểm tra khi nguồn thay đổi, và có giới hạn sử dụng ở mục 5. |
| Trình phát YouTube chính thức nhúng trong WebView | Phù hợp khi cần hiển thị video theo trải nghiệm YouTube. Chính sách trình phát nhúng giới hạn phát nền và tách âm thanh, API không cho app ép mức 360p. Tài khoản miễn phí có thể gặp quảng cáo. [Chính sách trình phát](https://developers.google.com/youtube/terms/developer-policies-guide) · [Chất lượng video](https://developers.google.com/youtube/iframe_api_revision_history) |
| Chuyển hàng đợi cho YouTube Music chính thức | Có thể đóng giao diện YouRandy nhưng trình phát ngoài phải tiếp tục chạy. Nghe nhạc không quảng cáo là quyền lợi Premium. Khó kiểm soát Resume và tổng RAM. [Quyền lợi YouTube Music](https://support.google.com/youtubemusic/answer/6313529) |

### Trách nhiệm và vòng đời

- **Giao diện Win32** nhận link/ID, hiển thị tiến độ và lỗi theo playlist, chọn các bài mở đầu, điều khiển phát. Danh sách dài chỉ dựng các dòng đang nhìn thấy. Có hai hành động tách biệt là **Shuffle mới** và **Resume**.
- **Bộ điều phối Rust** là nơi duy nhất cập nhật hàng đợi, vị trí và trạng thái. Nhận lệnh từ giao diện, biểu tượng khay hệ thống và Windows System Media Transport Controls (SMTC). Một cửa sổ Win32 cấp cao nhất (top-level HWND) thuộc tiến trình app, được giữ ẩn suốt phiên, giữ liên kết SMTC khi cửa sổ chính bị hủy. Chỉ một phiên bản app trên mỗi người dùng Windows. Mở app lần nữa đưa giao diện hiện tại trở lại. [SMTC](https://learn.microsoft.com/en-us/uwp/api/windows.media.systemmediatransportcontrols) · [Liên kết SMTC với cửa sổ desktop](https://learn.microsoft.com/en-us/windows/win32/api/systemmediatransportcontrolsinterop/nf-systemmediatransportcontrolsinterop-isystemmediatransportcontrolsinterop-getforwindow)
- **yt-dlp** chạy theo tác vụ hữu hạn để liệt kê playlist hoặc tìm định dạng cho một bài. **libmpv** nhận luồng đã chọn và phát tới thiết bị âm thanh mặc định. Chỉ có một bộ phát. Tắt hook tự tìm URL của mpv khi app đã đưa URL media trực tiếp. Đóng tác vụ trích xuất sau khi dùng. Kiểm tra và tính cả runtime JavaScript mà phiên bản yt-dlp yêu cầu trong bản phân phối và phép đo. [yt-dlp](https://github.com/yt-dlp/yt-dlp) · [Yêu cầu runtime](https://github.com/yt-dlp/yt-dlp/wiki/EJS) · [mpv](https://mpv.io/manual/stable/)
- **SQLite cục bộ**, đặt dưới thư mục dữ liệu người dùng của Windows, lưu danh mục, lịch sử và phiên. Tra cứu bài theo ID, chỉ đọc metadata cần hiển thị. App không có backend máy chủ.

## 3. Nhập playlist và tạo phiên

1. Nhận ID thuần hoặc URL YouTube/YouTube Music chứa tham số `list`. Với URL xem một video có kèm playlist, dùng ID playlist. Chuẩn hóa về ID, gộp các đầu vào trùng. Báo lỗi tại dòng nếu chỉ có link video và thiếu playlist. Bản đầu nhắm tới playlist có danh sách hữu hạn.
2. Lấy danh sách dạng phẳng, lần lượt qua hết các trang của từng playlist. Mỗi mục chỉ cần video ID, tiêu đề và vị trí gốc. Hiển thị số bài đã đọc và trạng thái từng playlist. Một mục đã xác định bị xóa hoặc riêng tư có thể bị loại kèm số lượng. Lỗi đọc trang, giới hạn truy cập hoặc hủy giữa chừng khiến lần nhập chưa hoàn tất.
3. Chỉ bật **Shuffle mới** khi mọi playlist đang chọn đã kết thúc liệt kê thành công và tổng hợp các playlist còn ít nhất một bài. Một playlist rỗng đã đọc xong vẫn là thành công. Cho phép thử lại playlist lỗi hoặc chủ động bỏ chọn nó. Nếu nguồn không cung cấp tổng tin cậy, dùng tín hiệu kết thúc phân trang thành công. Không coi danh sách một phần do lỗi là toàn bộ. Phiên đang nghe tiếp tục hoạt động trong lúc nhập.
4. Gộp theo **video ID** trên tất cả playlist trước khi chọn bài mở đầu và tính xác suất. Hai video khác ID nhưng cùng tên được giữ riêng vì có thể là hai bản thu. Mỗi bài mở đầu phải thuộc tập đã chọn và chỉ xuất hiện một lần. Nếu mọi bài đều được ghim, giữ đúng toàn bộ thứ tự người dùng đã chọn.
5. Tạo toàn bộ thứ tự mới trong bộ nhớ, lưu nguyên tử rồi mới chuyển sang bài đầu. Nếu hủy hoặc ghi thất bại, phiên cũ vẫn Resume được. Khi playlist nguồn đổi sau đó, phiên đã tạo tiếp tục dùng thứ tự đã lưu.

## 4. Shuffle và lịch sử nghe

Mặc định đề xuất duy nhất cho bản đầu là **shuffle có trọng số, không hoàn lại**. Mỗi bài đủ điều kiện xuất hiện đúng một lần trong phiên. Trọng số chỉ thay đổi cơ hội xuất hiện sớm. Bài vừa thêm và bài ở cuối playlist có cùng xác suất nếu lịch sử nghe bằng nhau.

- Với mỗi bài chưa ghim, lấy số lượt nghe hợp lệ tích lũy `c` theo video ID trên máy. Đề xuất `w = 1 / sqrt(1 + c)`. Ví dụ, một bài chưa nghe có trọng số 1, một bài đã nghe 3 lần có trọng số 0,5. Trong lần chọn đầu tiên giữa riêng hai bài này, xác suất là 2/3 và 1/3. Nhờ đó, bài quen vẫn có cơ hội lên đầu.
- Sinh một số ngẫu nhiên độc lập `u` trong khoảng mở (0, 1) cho mỗi bài. Tính `k = -ln(u) / w`, xếp tăng dần theo `k` rồi nối sau các bài ghim. Khi khóa bằng nhau, dùng khóa phụ ngẫu nhiên độc lập. Dùng nguồn ngẫu nhiên hệ điều hành để khởi tạo mỗi phiên mới, dùng seed cố định được tiêm vào khi kiểm thử. Chi phí O(n log n) thời gian và O(n) bộ nhớ cho n bài. Với mọi trọng số bằng nhau, mọi thứ tự đều có cùng cơ hội.
- Đề xuất tính **một lượt nghe** khi thời gian đã thực sự phát đạt `min(30 giây, 50% thời lượng)`. Nếu chưa biết thời lượng, dùng 30 giây. Loại thời gian tạm dừng, đợi mạng và phần nhảy qua do seek. Chỉ cộng một lần cho mỗi vị trí trong một phiên, kể cả sau Back, Resume hoặc khởi động lại. Cộng dồn phần nghe dở của chính vị trí đó. Bài ghim cũng góp vào lịch sử nếu nghe đủ.
- Chụp số lượt nghe khi tạo phiên. Phát thêm bài, bấm Back hay tăng lượt nghe chỉ ảnh hưởng lần **Shuffle mới** kế tiếp. Resume đọc trực tiếp thứ tự đã lưu.

## 5. Nguồn phát, quảng cáo và chất lượng tiếng

**Khả năng và điều kiện sử dụng.** YouTube Data API không cung cấp URL âm thanh để phát tùy ý. yt-dlp là công cụ bên thứ ba, phụ thuộc định dạng và cách YouTube cung cấp dữ liệu. Luồng media có thể thay đổi hoặc ngừng truy cập được. Điều khoản YouTube giới hạn truy cập tự động và việc sử dụng nội dung ngoài các trường hợp được cho phép. Kiểm tra quyền sử dụng và điều kiện nguồn trước khi phân phối phương thức phát này. [Điều khoản YouTube](https://www.youtube.com/static?template=terms) · [Chính sách API](https://developers.google.com/youtube/terms/developer-policies)

**Quảng cáo.** Mục tiêu trải nghiệm là không chèn quảng cáo của app và không bị ngắt bởi quảng cáo nền tảng. Phát một luồng âm thanh riêng có thể tránh quảng cáo vốn do trình phát chèn, nhưng không bảo đảm mọi nguồn đều sạch quảng cáo. Nội dung tài trợ nằm trong chính bản thu sẽ phát nguyên vẹn. Nếu chỉ có trình phát chính thức yêu cầu hiển thị video hoặc phát quảng cáo, báo bài không đáp ứng chế độ nghe nền. Không tự mở trình duyệt hoặc hứa gói miễn phí có quyền lợi Premium.

**Chọn định dạng cho bài hiện tại.** Chọn đúng track tiếng gốc của video, bỏ định dạng không phát được. So sánh chất lượng tiếng được nguồn công bố, xét codec, số kênh và bitrate trong các bản có thể so sánh. Ưu tiên thông tin chất lượng âm thanh cụ thể hơn nhãn chất lượng tổng của video. Khi thiếu dữ liệu, dùng xếp hạng chất lượng tiếng của bộ trích xuất và ghi nhận định dạng thực tế trong phép kiểm thử. Không suy ra chất lượng tiếng từ độ phân giải hình. [Trường và quy tắc chọn định dạng](https://github.com/yt-dlp/yt-dlp#format-selection)

| Các luồng phát được | Quyết định |
| --- | --- |
| Có bản chỉ có tiếng với chất lượng âm thanh cao nhất | Phát trực tiếp bản đó. Không tải hình, không mã hóa lại. |
| Chất lượng tiếng tốt nhất chỉ có ở bản ghép | Trong các bản có tiếng tương đương, chọn phần hình tốn ít băng thông nhất theo bitrate hình nếu biết, rồi độ phân giải thấp nhất. Tắt track video trong libmpv để tránh giải mã và vẽ. Phần byte hình vẫn phải truyền nếu nguồn ghép chung. |
| Bản 144p/360p có tiếng kém hơn bản ghép độ phân giải cao | Giữ bản có tiếng tốt hơn. Mốc 360p là ưu tiên giảm tải hình khi tiếng tương đương. Bản đầu không mở cửa sổ xem video. |

Mỗi lần bắt đầu hoặc Resume một bài, lấy URL media còn hiệu lực theo video ID. Chuyển các header cần thiết cho bộ phát trong bộ nhớ. Không lưu URL tạm hoặc header vào SQLite hay log. Bản đầu phát trực tuyến, dùng bộ đệm hữu hạn, không tải trước cả bài hay hàng nghìn luồng.

## 6. Điều khiển, lưu trữ và phục hồi

| Thao tác | Kết quả |
| --- | --- |
| Play/Pause | Điều khiển bài hiện tại. Khi đang đợi mạng, Pause hủy ý định tự phát đến khi người dùng bấm Play. |
| Next / Back | Tiến hoặc lùi đúng một vị trí của phiên. Back tại bài đầu giữ nguyên, Next tại bài cuối kết thúc phiên. Sự kiện kết thúc tự nhiên cũng tiến một vị trí. Back luôn về bài trước dù bài hiện tại đã phát lâu. |
| Đóng cửa sổ / mở lại | Hủy giao diện hiển thị và giữ bộ phát cùng biểu tượng khay hệ thống. Trạng thái đang phát hoặc tạm dừng được giữ. Mở lại khôi phục điều khiển cùng phiên. |
| Thoát từ khay | Lưu checkpoint, giải phóng thiết bị và kết thúc toàn bộ tiến trình con. Lần mở app sau hiển thị Resume và chờ thao tác của người dùng. |
| Resume | Khôi phục thứ tự, vị trí bài và thời điểm trong bài. Với phiên đã kết thúc, đề xuất hành động **Phát lại thứ tự này** bắt đầu từ bài đầu trong một phiên nghe mới. |

SQLite lưu các bản ghi logic sau. Chỉ cần giữ một phiên có thể Resume và lịch sử nghe dài hạn. Đánh phiên bản schema ngay từ bản đầu để khi nâng cấp vẫn đọc được phiên cũ.

| Bản ghi | Khóa và nội dung cần giữ |
| --- | --- |
| Bài và playlist | Video ID, tiêu đề, lượt nghe tích lũy. Playlist ID, tiêu đề, và danh sách thành viên của lần đọc hoàn tất gần nhất. |
| Phiên | ID phiên, các playlist đã chọn, con trỏ hàng đợi, offset media tính bằng mili giây và cờ đã kết thúc. |
| Mục trong phiên | Khóa (ID phiên, thứ tự), video ID duy nhất trong phiên, cờ ghim, thời gian thực nghe tích lũy, cờ đã tính lượt. |

Ghi checkpoint mỗi 5 giây đang phát và ngay khi Pause, đổi bài hoặc Thoát. Ghi cờ đã tính và bộ đếm lượt nghe trong cùng một giao dịch để tránh đếm hai lần khi mất điện. Lưu offset theo đồng hồ media, thời gian thực nghe theo thời gian phát. Sau sự cố có thể phát lại tối đa khoảng một chu kỳ checkpoint tính đến lần ghi thành công cuối. Nếu lưu lỗi, giữ dữ liệu gần nhất và hiển thị trạng thái lỗi lưu.

Mọi nguồn lệnh đi qua một bộ điều phối tuần tự. Gắn mã lượt phát với yêu cầu tìm luồng và sự kiện từ player. Khi Next liên tiếp, hủy tác vụ cũ và bỏ kết quả muộn thuộc bài cũ. SMTC cập nhật tên bài, trạng thái phát và các nút khả dụng. Khi kiểm thử, chọn YouRandy là phiên media được Windows điều khiển.

**Mất mạng và lỗi nguồn.** Mạng mất trên cả phiên thì tạm dừng tại bài hiện tại và cho Thử lại. URL hết hạn thì lấy lại một lần rồi tiếp tục ở offset đã lưu nếu nguồn hỗ trợ seek. Nếu chỉ một bài bị xóa, giới hạn vùng hoặc không có định dạng phát được, giữ vị trí của bài trong hàng đợi và ghi lý do dễ hiểu. Bỏ qua theo hướng đang duyệt (Back tiếp tục lùi, Next hoặc phát tự động tiếp tục tiến). Dừng tìm khi đến biên theo hướng đang duyệt hoặc sau 3 lỗi bài liên tiếp để người nghe chọn Thử lại hay Next. Lần bấm Back đến bài cũ cho phép thử lại. Tác vụ nhập mới có thể bị hủy mà không làm hỏng phiên.

## 7. Ngân sách tài nguyên và nghiệm thu

**Mốc đề xuất để kiểm tra tính khả thi.** Dùng bản Release x64, Windows 11, máy tham chiếu 4 lõi logic trở lên, 8 GB RAM, ghi model CPU và phiên bản công cụ. Ghi đầy đủ cây tiến trình gồm app, yt-dlp, runtime JS và các tiến trình con. Đo tổng Private Working Set của các tiến trình còn sống tại cùng thời điểm, CPU theo % tổng máy. Lấy mẫu mỗi giây cho giai đoạn ổn định. Khi nhập hoặc chuyển bài, lấy mẫu mỗi 50 ms, báo đỉnh quan sát được và chu kỳ lấy mẫu vì tiến trình rất ngắn có thể lọt giữa hai mẫu.

| Phép đo | Mục tiêu ban đầu |
| --- | --- |
| Phát luồng chỉ có tiếng, cửa sổ đóng, 10 phút sau 1 phút làm nóng | RAM p95 ≤ 100 MiB, CPU trung bình ≤ 2% toàn máy. Không còn yt-dlp/JS chạy khi bộ phát đã ổn định. |
| Các lần nhập danh sách hoặc chuyển bài | Đo đỉnh RAM toàn cây, thời gian lấy dữ liệu mạng và thời gian đến mẫu âm thanh đầu tiên riêng biệt. Mốc đỉnh RAM đề xuất ≤ 300 MiB. |
| Hàm shuffle 10.000 ID đã có trọng số trong bộ nhớ | p95 ≤ 150 ms trên 30 lượt, không tính mạng, SQLite hoặc dựng giao diện. Trong phép đo toàn luồng, báo thêm thời gian ghi hàng đợi. |
| Đóng/mở giao diện và chuyển bài liên tục | Sau 100 lần chuyển bài, không còn tác vụ cũ hay thêm bộ phát. Ghi chênh RAM ổn định ở đầu/cuối sau làm nóng để phát hiện rò rỉ. |

Nếu vượt mốc, lưu số đo và xác định chi phí thuộc UI, bộ đệm, bộ phát hay trích xuất trước khi đổi công nghệ. Giữ nguyên chất lượng âm thanh trong mọi phép so sánh.

| Kiểm thử | Điều kiện đạt |
| --- | --- |
| Nhập nhiều playlist | Dùng dữ liệu 10.000 mục có nhiều trang và ID trùng. Chưa thể shuffle khi trang cuối còn thiếu. Lỗi hoặc hủy giữa chừng giữ được phiên trước. Tổng ID duy nhất khớp dữ liệu mẫu. Thêm một playlist rỗng vẫn tạo được phiên khi playlist khác còn bài. |
| Tính đúng của shuffle | Kiểm tra tập rỗng, 1 bài, mọi bài được ghim, 0 bài ghim và ghim nhiều bài. Mỗi ID xuất hiện đúng một lần. Với 20.000 seed cố định và hai trọng số 1 và 0,5, tỷ lệ bài nặng hơn đứng đầu nằm trong 64–69%. Hai bài bằng trọng số nằm trong 48–52%, kể cả khi đảo thứ tự nhập. |
| Lịch sử và Resume | Bỏ qua sau 3 giây, seek, Pause, nghe tiếp đến ngưỡng, Back và khởi động lại. Lượt nghe tăng đúng một lần. Thay đổi playlist nguồn rồi Resume vẫn trả về đúng thứ tự và checkpoint. |
| Chất lượng nguồn | Mẫu định dạng gồm audio riêng, hai bản ghép cùng tiếng khác hình, và bản hình thấp có tiếng kém hơn. Kiểm tra format ID được chọn, track hình tắt, không mã hóa lại. Kiểm tra thêm một nguồn thực tế được phép dùng. |
| Điều khiển Windows | Thử bàn phím media và tai nghe thực khi giao diện mở, đóng và mở lại. Mỗi lần nhấn hợp lệ đổi đúng một bài phát được. Với A–B–C và B đã bị xóa, Back từ C về A, Next từ A đến C. Next liên tục và sự kiện kết thúc muộn không làm phát nhầm bài. |
| Phục hồi và thoát | Mô phỏng hết hạn URL, mất mạng, lỗi nguồn liên tiếp, mất tiến trình trước/sau commit SQLite. Giữ nguyên hàng đợi và lượt nghe đã commit. Thoát hẳn giải phóng thiết bị cùng các tiến trình con. |

**Kiểm chứng nền tảng trước khi đầu tư giao diện.** Trên một máy Windows sạch, dùng playlist thử được phép sử dụng, xác minh liệt kê đủ trang, tìm luồng, phát nền, chuyển bài qua SMTC, và đo cả đỉnh lẫn mức ổn định. Ghi phiên bản libmpv, yt-dlp, runtime đi kèm và giấy phép đúng của bản đóng gói. Nếu nguồn thực tế không đáp ứng điều kiện phát hoặc ngân sách, báo rõ kết quả để duyệt lại lựa chọn. Kiểm thử thuật toán và Resume vẫn chạy độc lập bằng dữ liệu mẫu.
