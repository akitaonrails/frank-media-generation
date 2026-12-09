fn main() {
    topcoat::tailwind::BuildConfig::new()
        .input("styles.css")
        .render()
        .expect("failed to compile Tailwind CSS via Topcoat");
}
