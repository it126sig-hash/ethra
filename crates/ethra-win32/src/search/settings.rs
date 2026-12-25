#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Setting {
    pub name: &'static str,
    pub aliases: &'static str,
    uri: &'static str,
}

impl Setting {
    pub fn launch(&self) -> Result<(), String> {
        super::shell_open(self.uri.as_ref())
    }
}

// https://learn.microsoft.com/windows/apps/develop/launch/launch-settings
pub fn settings() -> &'static [Setting] {
    macro_rules! pages {
        ($($name:literal,$aliases:literal,$slug:literal;)*) => {
            &[$(Setting{name:$name,aliases:$aliases,uri:concat!("ms-settings:",$slug)}),*]
        }
    }
    pages!(
        "Windows Settings","pengaturan,setelan,settings","";
        "Display","layar,tampilan,kecerahan,brightness,resolution,monitor","display";
        "Sound","suara,audio,volume,speaker,mikrofon","sound";
        "Volume mixer","mixer volume,audio aplikasi","apps-volume";
        "Bluetooth","perangkat,devices","bluetooth";
        "Wi-Fi","wifi,jaringan nirkabel,wireless","network-wifi";
        "Network & internet","jaringan,internet","network-status";
        "VPN","jaringan pribadi","network-vpn";
        "Mobile hotspot","hotspot seluler","network-mobilehotspot";
        "Airplane mode","mode pesawat","network-airplanemode";
        "Mouse","tetikus,pointer","mousetouchpad";
        "Touchpad","panel sentuh","devices-touchpad";
        "Printers & scanners","pencetak,pemindai","printers";
        "Installed apps","aplikasi terinstal,uninstall,hapus aplikasi","appsfeatures";
        "Startup apps","aplikasi awal,startup","startupapps";
        "Default apps","aplikasi bawaan,browser","defaultapps";
        "Personalization","personalisasi","personalization";
        "Background","wallpaper,latar belakang","personalization-background";
        "Colors","warna,dark mode,mode gelap","colors";
        "Themes","tema","themes";
        "Taskbar","bilah tugas","taskbar";
        "Lock screen","layar kunci","lockscreen";
        "Sign-in options","password,kata sandi,pin,login","signinoptions";
        "Privacy","privasi,permissions,izin","privacy";
        "Microphone privacy","izin mikrofon","privacy-microphone";
        "Camera privacy","izin kamera","privacy-webcam";
        "Clipboard","papan klip,salin","clipboard";
        "About","tentang,specifications,spesifikasi","about";
        "Windows Update","pembaruan windows,updates","windowsupdate";
        "Power & battery","daya,baterai,sleep","powersleep";
        "Storage","penyimpanan,disk","storagesense";
        "Date & time","tanggal,waktu,jam","dateandtime";
        "Language","bahasa","regionlanguage";
        "Notifications","notifikasi,pemberitahuan","notifications";
    )
}
#[cfg(test)]
mod tests {
    #[test]
    fn settings_aliases_are_not_targets() {
        let wifi = super::settings()
            .iter()
            .find(|s| s.aliases.split(',').any(|a| a == "wifi"))
            .unwrap();
        assert_eq!(wifi.uri, "ms-settings:network-wifi");
        assert!(wifi.aliases.contains("jaringan"));
    }
}
