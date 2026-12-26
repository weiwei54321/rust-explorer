// @name 天氣面板
// @name:zh-CN 天气面板
// @name:en Weather panel
// @name:ja 天気パネル
// @name:ko 날씨 패널
// @version 1.0
// @author RustExplorer
// @about 在旁邊的面板顯示目前天氣和五天預報，可以選地點，每 30 分鐘更新一次。會把選的經緯度送到 Open-Meteo 查詢
// @about:zh-CN 在旁边的面板显示当前天气和五天预报，可以选地点，每 30 分钟更新一次。会把所选的经纬度发送到 Open-Meteo 查询
// @about:en Shows the current weather and a five-day forecast in a side panel for a place you choose, updated every 30 minutes. Sends the coordinates to Open-Meteo
// @about:ja 選んだ場所の現在の天気と 5 日間の予報を横のパネルに表示し、30 分ごとに更新します。緯度と経度を Open-Meteo に送信します
// @about:ko 고른 곳의 현재 날씨와 5일 예보를 옆 패널에 보여 주고 30분마다 새로 고칩니다. 위도와 경도를 Open-Meteo로 보냅니다
// @permission network ui auto
// @host api.open-meteo.com
// @button toolbar refresh 天氣
// @on start timer:30

refresh();

fn refresh() {
    let place = load("place", "臺北");
    // 網址的前半段固定，只有經緯度會變
    let r = http_get("https://api.open-meteo.com/v1/forecast?forecast_days=5&timezone=auto"
        + "&current=temperature_2m,relative_humidity_2m,wind_speed_10m,weather_code"
        + "&daily=weather_code,temperature_2m_min,temperature_2m_max,precipitation_probability_max"
        + `&latitude=${load("lat", 25.04)}&longitude=${load("lon", 121.56)}`);
    if !r.ok {
        show_panel("天氣", [
            label(`網站回應錯誤：${r.status}`),
            row([button("再試一次", "refresh"), button("設定", "settings")]),
        ]);
        return;
    }
    let all = parse_json(r.body.text());
    let now = all.current;
    let days = all.daily;
    let rows = [];
    for (day, i) in days.time {
        rows.push([
            day.sub_string(5),
            sky(days.weather_code[i]),
            `${whole(days.temperature_2m_min[i])}～${whole(days.temperature_2m_max[i])}°C`,
            `${days.precipitation_probability_max[i]}%`,
        ]);
    }
    show_panel("天氣", [
        heading(`${place}　${now.temperature_2m}°C　${sky(now.weather_code)}`),
        label(`濕度 ${now.relative_humidity_2m}%　風速 ${now.wind_speed_10m} km/h`),
        line(),
        table(["日期", "天氣", "氣溫", "降雨"], rows),
        line(),
        row([button("重新整理", "refresh"), button("設定", "settings"), button("關閉", "hide")]),
    ]);
}

fn on_start() {
    refresh();
}

fn on_timer() {
    refresh();
}

fn hide() {
    close_panel();
}

// 名稱、緯度、經度
fn places() {
    [
        ["基隆", 25.13, 121.74], ["臺北", 25.04, 121.56], ["桃園", 24.99, 121.31], ["新竹", 24.80, 120.97],
        ["苗栗", 24.56, 120.82], ["臺中", 24.15, 120.67], ["彰化", 24.08, 120.54], ["南投", 23.91, 120.68],
        ["雲林", 23.71, 120.54], ["嘉義", 23.48, 120.45], ["臺南", 22.99, 120.21], ["高雄", 22.63, 120.30],
        ["屏東", 22.67, 120.49], ["宜蘭", 24.76, 121.75], ["花蓮", 23.98, 121.60], ["臺東", 22.76, 121.14],
        ["澎湖", 23.57, 119.58], ["金門", 24.43, 118.32], ["馬祖", 26.16, 119.95],
    ]
}

fn settings() {
    let names = places().map(|p| p[0]);
    names.push("自訂");
    show_window("天氣設定", [
        choice("place", "地點", names, load("place", "臺北")),
        label("選「自訂」時才會用到下面的經緯度："),
        number("lat", "緯度", load("lat", 25.04), -90, 90),
        number("lon", "經度", load("lon", 121.56), -180, 180),
        primary_button("套用", "apply"),
    ]);
}

fn apply() {
    let v = values();
    save("place", v.place);
    save("lat", v.lat);
    save("lon", v.lon);
    for p in places() {
        if p[0] == v.place {
            save("lat", p[1]);
            save("lon", p[2]);
        }
    }
    close_window();
    refresh();
}

// 四捨五入成整數，表格才放得下
fn whole(n) {
    n.to_float().round().to_int()
}

// 天氣代碼的意思見 https://open-meteo.com/en/docs
fn sky(code) {
    if code == 0 { "晴" }
    else if code <= 2 { "多雲" }
    else if code == 3 { "陰" }
    else if code <= 48 { "霧" }
    else if code <= 57 { "毛毛雨" }
    else if code <= 67 { "雨" }
    else if code <= 77 { "雪" }
    else if code <= 82 { "陣雨" }
    else if code <= 86 { "陣雪" }
    else { "雷雨" }
}
