Name:           drivevfs
Version:        0.1.0
Release:        1%{?dist}
Summary:        On-demand Google Drive FUSE client for Linux written in Rust

License:        Apache-2.0
URL:            https://example.invalid/drivevfs
Source0:        %{name}-%{version}.tar.gz

BuildRequires:  cargo
BuildRequires:  rustc
BuildRequires:  gcc
BuildRequires:  pkgconf-pkg-config
BuildRequires:  gtk4-devel
BuildRequires:  libadwaita-devel
Requires:       fuse3
Requires:       gtk4
Requires:       libadwaita

%description
drivevfs is a 100% Rust Linux Files-On-Demand client for Google Drive.
It ships a headless fuse3 daemon (drivevfsd), a thin CLI (drivevfs),
and a StatusNotifierItem tray + native GTK4/libadwaita GUI (drivevfs-gui).

%prep
%autosetup

%build
cargo build --release --workspace --locked

%install
install -Dm755 target/release/drivevfsd %{buildroot}%{_bindir}/drivevfsd
install -Dm755 target/release/drivevfs %{buildroot}%{_bindir}/drivevfs
install -Dm755 target/release/drivevfs-gui %{buildroot}%{_bindir}/drivevfs-gui
install -Dm644 packaging/systemd/drivevfsd.service %{buildroot}%{_userunitdir}/drivevfsd.service
install -Dm644 packaging/desktop/dev.drivevfs.Gui.desktop %{buildroot}%{_datadir}/applications/dev.drivevfs.Gui.desktop
install -Dm644 packaging/icons/dev.drivevfs.Gui.svg %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/dev.drivevfs.Gui.svg

%files
%license README.md
%{_bindir}/drivevfsd
%{_bindir}/drivevfs
%{_bindir}/drivevfs-gui
%{_userunitdir}/drivevfsd.service
%{_datadir}/applications/dev.drivevfs.Gui.desktop
%{_datadir}/icons/hicolor/scalable/apps/dev.drivevfs.Gui.svg
