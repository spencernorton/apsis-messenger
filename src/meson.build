subdir('ui')

global_conf = configuration_data()
global_conf.set_quoted('APP_ID', application_id)
global_conf.set_quoted('PKGDATADIR', pkgdatadir)
global_conf.set_quoted('PROFILE', profile)
global_conf.set_quoted('VERSION', version + version_suffix)
global_conf.set_quoted('GETTEXT_PACKAGE', gettext_package)
global_conf.set_quoted('LOCALEDIR', localedir)
global_conf.set('TG_API_ID', tg_api_id)
global_conf.set_quoted('TG_API_HASH', tg_api_hash)
config = configure_file(
  input: 'config.rs.in',
  output: 'config.rs',
  configuration: global_conf
)
# Copy the config.rs output to the source directory.
run_command(
  'cp',
  meson.project_build_root() / 'src' / 'config.rs',
  meson.project_source_root() / 'src' / 'config.rs',
  check: true
)

cargo_options = [ '--manifest-path', meson.project_source_root() / 'Cargo.toml' ]
cargo_options += [ '--target-dir', meson.project_build_root() / 'src' ]

if get_option('profile') == 'default'
  cargo_options += [ '--release' ]
  rust_target = 'release'
  message('Building in release mode')
else
  rust_target = 'debug'
  message('Building in debug mode')
endif

rustflags = [
  '--remap-path-prefix=' + meson.project_source_root() + '=/build/apsis-messenger',
  '--remap-path-prefix=' + meson.project_build_root() + '=/build/apsis-messenger-build',
]
private_libdir = get_option('private_libdir')
if private_libdir != ''
  rustflags += [ '-C', 'link-arg=-Wl,-rpath,' + private_libdir ]
endif
rustflags_str = ' '.join(rustflags)

custom_target(
  'cargo-build',
  build_by_default: true,
  build_always_stale: true,
  output: meson.project_name(),
  console: true,
  install: true,
  install_dir: bindir,
  depends: resources,
  command: [
    'sh', '-c',
    'RUSTFLAGS="${RUSTFLAGS:-} $1" "$2" build --locked --manifest-path "$3" --target-dir "$4" $5 && cp "$6" "$7"',
    'sh',
    rustflags_str,
    cargo.full_path(),
    meson.project_source_root() / 'Cargo.toml',
    meson.project_build_root() / 'src',
    ' '.join([rust_target == 'release' ? '--release' : '', get_option('qa') ? '--features=qa' : '']),
    'src' / rust_target / meson.project_name(),
    '@OUTPUT@',
  ]
)

cargo = find_program('cargo', required: true)
cargo_target_dir = meson.project_build_root() / 'target'
cargo_home = meson.project_build_root() / 'cargo-home'
manifest_path = meson.project_source_root() / 'Cargo.toml'
test (
  'clippy',
  cargo,
  args: [
    'clippy',
    '--manifest-path=@0@'.format(manifest_path),
    '--target-dir=@0@'.format(cargo_target_dir),
    '--',
    '-D',
    'warnings',
  ],
  env: [
    'CARGO_HOME=@0@'.format(cargo_home),
  ],
  timeout: 300, # Give cargo more time
)
