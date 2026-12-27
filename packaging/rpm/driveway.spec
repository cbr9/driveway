Name:           driveway
Version:        0.1.0
Release:        1%{?dist}
Summary:        On-demand Google Drive FUSE client for Linux written in Rust

License:        Apache-2.0
URL:            https://github.com/cbr9/driveway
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
driveway is a 100% Rust Linux Files-On-Demand client for Google Drive.
It ships a headless fuse3 daemon (drivewayd), a thin CLI (driveway),
and a StatusNotifierItem tray + native GTK4/libadwaita GUI (driveway-gui).

%prep
%autosetup

%build
cargo build --release --workspace --locked

%install
install -Dm755 target/release/drivewayd %{buildroot}%{_bindir}/drivewayd
install -Dm755 target/release/driveway %{buildroot}%{_bindir}/driveway
install -Dm755 target/release/driveway-gui %{buildroot}%{_bindir}/driveway-gui
install -Dm644 packaging/systemd/drivewayd.service %{buildroot}%{_userunitdir}/drivewayd.service
install -Dm644 packaging/desktop/dev.driveway.Gui.desktop %{buildroot}%{_datadir}/applications/dev.driveway.Gui.desktop
install -Dm644 packaging/icons/dev.driveway.Gui.svg %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/dev.driveway.Gui.svg

%files
%license README.md
%{_bindir}/drivewayd
%{_bindir}/driveway
%{_bindir}/driveway-gui
%{_userunitdir}/drivewayd.service
%{_datadir}/applications/dev.driveway.Gui.desktop
%{_datadir}/icons/hicolor/scalable/apps/dev.driveway.Gui.svg
