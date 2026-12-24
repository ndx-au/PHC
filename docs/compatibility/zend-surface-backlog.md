# Zend-surface gaps backlog

Static inventory from `phc check` on preserved fixtures, classified against
host PHP 8.4 `get_defined_functions()["internal"]`. This is a **backlog**, not
an acceptance bar. App/userland symbols (`t()`, WordPress helpers, Composer
classes under excluded `vendor/`) are omitted from the gap list.

## Snapshot

| Fixture | PHP files | Parse errors | Check unsupported fns | Unresolved classes | Missing PHP-internal fns |
|---------|-----------|--------------|-----------------------|--------------------|--------------------------|
| Drupal `scratch/drupal-standard/web` (`--exclude vendor`) | 11391 | 4 | 220 | 601 | 67 |
| WordPress `scratch/wordpress-standard/public` (`--exclude vendor --exclude wp-content`) | 1316 | 0 | 176 | 60 | 146 |

Generated: 2026-11-15 with `target/release/phc check … --json`.

## Families (priority order by combined call sites)

### `pack_unpack` (2 symbols, ~116 call sites)

| Function | Drupal uses | WP uses | Example |
|----------|-------------|---------|---------|
| `unpack` | 0 | 75 | `wp-admin/includes/class-pclzip.php:2856` |
| `pack` | 0 | 41 | `wp-admin/includes/class-pclzip.php:3043` |

### `gd_image` (26 symbols, ~86 call sites)

| Function | Drupal uses | WP uses | Example |
|----------|-------------|---------|---------|
| `image_type_to_extension` | 12 | 0 | `core/modules/system/src/Plugin/ImageToolkit/GDToolkit.php:161` |
| `imagealphablending` | 3 | 4 | `wp-admin/includes/image.php:1253` |
| `imagecolorsforindex` | 6 | 0 | `core/modules/system/src/Plugin/ImageToolkit/GDToolkit.php:327` |
| `imagesavealpha` | 2 | 4 | `wp-admin/includes/image.php:1254` |
| `imagecolortransparent` | 5 | 0 | `core/modules/system/src/Plugin/ImageToolkit/GDToolkit.php:315` |
| `imagecolorallocatealpha` | 4 | 1 | `wp-includes/class-wp-image-editor-gd.php:418` |
| `imagecolorallocate` | 4 | 0 | `core/lib/Drupal/Component/Utility/Random.php:345` |
| `imagecolorat` | 4 | 0 | `core/tests/Drupal/KernelTests/Core/Image/GdToolkitGifImageManipulationTest.php:49` |
| `imagefill` | 4 | 0 | `core/modules/image/tests/src/Kernel/ImageFormatterTest.php:127` |
| `imageistruecolor` | 3 | 1 | `wp-includes/class-wp-image-editor-gd.php:548` |
| `imageavif` | 1 | 3 | `wp-admin/includes/image-edit.php:401` |
| `imagerotate` | 1 | 2 | `wp-admin/includes/image-edit.php:550` |
| `exif_read_data` | 0 | 3 | `wp-admin/includes/image.php:949` |
| `imagewebp` | 0 | 3 | `wp-admin/includes/image-edit.php:395` |
| `imagecreate` | 2 | 0 | `core/lib/Drupal/Component/Utility/Random.php:343` |
| `imagecolorstotal` | 1 | 1 | `wp-includes/class-wp-image-editor-gd.php:549` |
| `imagecopy` | 1 | 1 | `wp-admin/includes/image-edit.php:619` |
| `imagecreatefromwebp` | 0 | 2 | `wp-admin/includes/image.php:1231` |
| `imagecolorexactalpha` | 1 | 0 | `core/modules/system/src/Plugin/ImageToolkit/Operation/gd/Rotate.php:104` |
| `imageellipse` | 1 | 0 | `core/lib/Drupal/Component/Utility/Random.php:354` |
| `imagefilledrectangle` | 1 | 0 | `core/lib/Drupal/Component/Utility/Random.php:348` |
| `imagefilter` | 1 | 0 | `core/modules/system/src/Plugin/ImageToolkit/Operation/gd/Desaturate.php:38` |
| `imageantialias` | 0 | 1 | `wp-includes/class-wp-image-editor-gd.php:388` |
| `imagecreatefromavif` | 0 | 1 | `wp-includes/class-wp-image-editor-gd.php:116` |
| `imageinterlace` | 0 | 1 | `wp-includes/class-wp-image-editor-gd.php:539` |
| `imagetruecolortopalette` | 0 | 1 | `wp-includes/class-wp-image-editor-gd.php:549` |

### `other` (48 symbols, ~70 call sites)

| Function | Drupal uses | WP uses | Example |
|----------|-------------|---------|---------|
| `chgrp` | 1 | 2 | `wp-admin/includes/class-wp-filesystem-direct.php:134` |
| `chown` | 1 | 2 | `wp-admin/includes/class-wp-filesystem-direct.php:226` |
| `libxml_get_last_error` | 1 | 1 | `wp-includes/SimplePie/src/Parser.php:216` |
| `phpinfo` | 1 | 1 | `wp-includes/functions.php:6310` |
| `crypt` | 0 | 2 | `wp-includes/class-phpass.php:225` |
| `ctype_print` | 0 | 2 | `wp-includes/SimplePie/src/Enclosure.php:255` |
| `finfo_close` | 0 | 2 | `wp-includes/functions.php:3212` |
| `finfo_file` | 0 | 2 | `wp-includes/functions.php:3209` |
| `finfo_open` | 0 | 2 | `wp-includes/functions.php:3208` |
| `get_defined_constants` | 0 | 2 | `wp-admin/includes/class-pclzip.php:5687` |
| `inet_pton` | 0 | 2 | `wp-includes/functions.php:8428` |
| `iptcparse` | 0 | 2 | `wp-admin/includes/image.php:874` |
| `openssl_pkcs7_sign` | 0 | 2 | `wp-includes/PHPMailer/PHPMailer.php:3297` |
| `openssl_pkey_free` | 0 | 2 | `wp-includes/PHPMailer/PHPMailer.php:5233` |
| `openssl_pkey_get_private` | 0 | 2 | `wp-includes/PHPMailer/PHPMailer.php:5226` |
| `openssl_x509_parse` | 0 | 2 | `wp-includes/Requests/src/Transport/Fsockopen.php:492` |
| `pclose` | 0 | 2 | `wp-includes/PHPMailer/PHPMailer.php:1949` |
| `popen` | 0 | 2 | `wp-includes/PHPMailer/PHPMailer.php:1941` |
| `posix_getgrgid` | 0 | 2 | `wp-admin/includes/class-wp-filesystem-direct.php:310` |
| `posix_getpwuid` | 0 | 2 | `wp-admin/includes/class-wp-filesystem-direct.php:265` |
| `openlog` | 1 | 0 | `core/modules/syslog/src/Logger/SysLog.php:63` |
| `preg_filter` | 1 | 0 | `core/tests/Drupal/TestTools/Extension/DeprecationBridge/DeprecationHandler.php:129` |
| `syslog` | 1 | 0 | `core/modules/syslog/src/Logger/SysLog.php:116` |
| `time_sleep_until` | 1 | 0 | `core/modules/system/tests/modules/entity_test/src/Plugin/Field/FieldType/ChangedTestItem.php:44` |
| `curl_multi_add_handle` | 0 | 1 | `wp-includes/Requests/src/Transport/Curl.php:263` |
| `curl_multi_close` | 0 | 1 | `wp-includes/Requests/src/Transport/Curl.php:325` |
| `curl_multi_exec` | 0 | 1 | `wp-includes/Requests/src/Transport/Curl.php:276` |
| `curl_multi_info_read` | 0 | 1 | `wp-includes/Requests/src/Transport/Curl.php:282` |
| `curl_multi_init` | 0 | 1 | `wp-includes/Requests/src/Transport/Curl.php:254` |
| `curl_multi_remove_handle` | 0 | 1 | `wp-includes/Requests/src/Transport/Curl.php:309` |
| `dl` | 0 | 1 | `wp-admin/includes/class-ftp.php:912` |
| `exif_imagetype` | 0 | 1 | `wp-includes/functions.php:3376` |
| `get_html_translation_table` | 0 | 1 | `wp-includes/formatting.php:4704` |
| `inet_ntop` | 0 | 1 | `wp-includes/functions.php:8428` |
| `ini_get_all` | 0 | 1 | `wp-includes/load.php:1720` |
| `libxml_set_external_entity_loader` | 0 | 1 | `wp-includes/ID3/getid3.lib.php:763` |
| `mime_content_type` | 0 | 1 | `wp-includes/ms-files.php:41` |
| `normalizer_is_normalized` | 0 | 1 | `wp-includes/formatting.php:1625` |
| `normalizer_normalize` | 0 | 1 | `wp-includes/formatting.php:1626` |
| `openssl_decrypt` | 0 | 1 | `wp-includes/sodium_compat/src/Compat.php:632` |
| `openssl_encrypt` | 0 | 1 | `wp-includes/sodium_compat/src/Compat.php:692` |
| `openssl_error_string` | 0 | 1 | `wp-includes/PHPMailer/PHPMailer.php:3326` |
| `openssl_get_cipher_methods` | 0 | 1 | `wp-includes/sodium_compat/src/Compat.php:572` |
| `openssl_sign` | 0 | 1 | `wp-includes/PHPMailer/PHPMailer.php:5230` |
| `quoted_printable_decode` | 0 | 1 | `wp-mail.php:204` |
| `quoted_printable_encode` | 0 | 1 | `wp-includes/PHPMailer/PHPMailer.php:3930` |
| `strftime` | 0 | 1 | `wp-includes/SimplePie/src/Item.php:745` |
| `zend_version` | 0 | 1 | `wp-includes/Text/Diff.php:127` |

### `xml_parser` (17 symbols, ~63 call sites)

| Function | Drupal uses | WP uses | Example |
|----------|-------------|---------|---------|
| `xml_parser_free` | 0 | 9 | `wp-admin/link-parse-opml.php:102` |
| `xml_parse` | 0 | 6 | `wp-admin/link-parse-opml.php:91` |
| `xml_parser_create` | 0 | 6 | `wp-admin/link-parse-opml.php:86` |
| `simplexml_import_dom` | 4 | 1 | `wp-includes/class-wp-oembed.php:724` |
| `xml_get_error_code` | 0 | 5 | `wp-admin/link-parse-opml.php:95` |
| `xml_parser_set_option` | 0 | 5 | `wp-includes/IXR/class-IXR-message.php:94` |
| `xml_set_element_handler` | 0 | 5 | `wp-admin/link-parse-opml.php:89` |
| `xml_error_string` | 0 | 4 | `wp-admin/link-parse-opml.php:95` |
| `xml_get_current_line_number` | 0 | 4 | `wp-admin/link-parse-opml.php:96` |
| `xml_set_character_data_handler` | 0 | 4 | `wp-includes/IXR/class-IXR-message.php:97` |
| `xml_get_current_column_number` | 0 | 2 | `wp-includes/SimplePie/src/Parser.php:167` |
| `xml_parse_into_struct` | 0 | 2 | `wp-includes/SimplePie/src/Parser.php:130` |
| `xml_parser_create_ns` | 0 | 2 | `wp-includes/SimplePie/src/Parser.php:139` |
| `xml_get_current_byte_index` | 0 | 1 | `wp-includes/SimplePie/src/Parser.php:168` |
| `xml_set_default_handler` | 0 | 1 | `wp-includes/atomlib.php:164` |
| `xml_set_end_namespace_decl_handler` | 0 | 1 | `wp-includes/atomlib.php:166` |
| `xml_set_start_namespace_decl_handler` | 0 | 1 | `wp-includes/atomlib.php:165` |

### `sockets` (15 symbols, ~55 call sites)

| Function | Drupal uses | WP uses | Example |
|----------|-------------|---------|---------|
| `socket_last_error` | 0 | 15 | `wp-admin/includes/class-ftp-sockets.php:40` |
| `socket_strerror` | 0 | 15 | `wp-admin/includes/class-ftp-sockets.php:40` |
| `socket_close` | 0 | 6 | `wp-admin/includes/class-ftp-sockets.php:41` |
| `socket_accept` | 0 | 2 | `wp-admin/includes/class-ftp-sockets.php:179` |
| `socket_connect` | 0 | 2 | `wp-admin/includes/class-ftp-sockets.php:60` |
| `socket_create` | 0 | 2 | `wp-admin/includes/class-ftp-sockets.php:54` |
| `socket_getsockname` | 0 | 2 | `wp-admin/includes/class-ftp-sockets.php:141` |
| `socket_read` | 0 | 2 | `wp-admin/includes/class-ftp-sockets.php:79` |
| `socket_set_option` | 0 | 2 | `wp-admin/includes/class-ftp-sockets.php:39` |
| `socket_write` | 0 | 2 | `wp-admin/includes/class-ftp-sockets.php:99` |
| `socket_bind` | 0 | 1 | `wp-admin/includes/class-ftp-sockets.php:146` |
| `socket_get_status` | 0 | 1 | `wp-includes/class-snoopy.php:1113` |
| `socket_listen` | 0 | 1 | `wp-admin/includes/class-ftp-sockets.php:151` |
| `socket_set_blocking` | 0 | 1 | `wp-includes/class-pop3.php:108` |
| `socket_set_timeout` | 0 | 1 | `wp-includes/class-snoopy.php:847` |

### `hash_streaming` (5 symbols, ~54 call sites)

| Function | Drupal uses | WP uses | Example |
|----------|-------------|---------|---------|
| `hash_final` | 0 | 17 | `wp-includes/ID3/getid3.lib.php:821` |
| `hash_init` | 0 | 17 | `wp-includes/ID3/getid3.lib.php:815` |
| `hash_update` | 0 | 7 | `wp-includes/ID3/getid3.lib.php:818` |
| `md5_file` | 0 | 7 | `wp-admin/includes/class-core-upgrader.php:417` |
| `sha1_file` | 4 | 2 | `wp-includes/ID3/getid3.php:1853` |

### `ftp_ssh` (24 symbols, ~48 call sites)

| Function | Drupal uses | WP uses | Example |
|----------|-------------|---------|---------|
| `ftp_chdir` | 5 | 5 | `wp-admin/includes/class-wp-filesystem-ftpext.php:302` |
| `ftp_pwd` | 4 | 2 | `wp-admin/includes/class-wp-filesystem-ftpext.php:284` |
| `ftp_nlist` | 2 | 1 | `wp-admin/includes/class-wp-filesystem-ftpext.php:492` |
| `ftp_rmdir` | 1 | 2 | `wp-admin/includes/class-wp-filesystem-ftpext.php:458` |
| `ftp_chmod` | 1 | 1 | `wp-admin/includes/class-wp-filesystem-ftpext.php:342` |
| `ftp_connect` | 1 | 1 | `wp-admin/includes/class-wp-filesystem-ftpext.php:135` |
| `ftp_delete` | 1 | 1 | `wp-admin/includes/class-wp-filesystem-ftpext.php:454` |
| `ftp_login` | 1 | 1 | `wp-admin/includes/class-wp-filesystem-ftpext.php:151` |
| `ftp_mkdir` | 1 | 1 | `wp-admin/includes/class-wp-filesystem-ftpext.php:642` |
| `ftp_size` | 1 | 1 | `wp-admin/includes/class-wp-filesystem-ftpext.php:598` |
| `ftp_cdup` | 1 | 0 | `core/lib/Drupal/Core/FileTransfer/FTPExtension.php:83` |
| `ftp_put` | 1 | 0 | `core/lib/Drupal/Core/FileTransfer/FTPExtension.php:49` |
| `ftp_close` | 0 | 1 | `wp-admin/includes/class-wp-filesystem-ftpext.php:894` |
| `ftp_fget` | 0 | 1 | `wp-admin/includes/class-wp-filesystem-ftpext.php:196` |
| `ftp_fput` | 0 | 1 | `wp-admin/includes/class-wp-filesystem-ftpext.php:266` |
| `ftp_get_option` | 0 | 1 | `wp-admin/includes/class-wp-filesystem-ftpext.php:167` |
| `ftp_mdtm` | 0 | 1 | `wp-admin/includes/class-wp-filesystem-ftpext.php:586` |
| `ftp_pasv` | 0 | 1 | `wp-admin/includes/class-wp-filesystem-ftpext.php:165` |
| `ftp_rawlist` | 0 | 1 | `wp-admin/includes/class-wp-filesystem-ftpext.php:837` |
| `ftp_rename` | 0 | 1 | `wp-admin/includes/class-wp-filesystem-ftpext.php:433` |
| `ftp_set_option` | 0 | 1 | `wp-admin/includes/class-wp-filesystem-ftpext.php:168` |
| `ftp_site` | 0 | 1 | `wp-admin/includes/class-wp-filesystem-ftpext.php:339` |
| `ftp_ssl_connect` | 0 | 1 | `wp-admin/includes/class-wp-filesystem-ftpext.php:133` |
| `ftp_systype` | 0 | 1 | `wp-admin/includes/class-wp-filesystem-ftpext.php:693` |

### `fs_unix` (4 symbols, ~31 call sites)

| Function | Drupal uses | WP uses | Example |
|----------|-------------|---------|---------|
| `symlink` | 18 | 0 | `core/lib/Drupal/Core/Test/TestDatabase.php:100` |
| `dir` | 6 | 2 | `wp-admin/includes/class-wp-filesystem-direct.php:665` |
| `umask` | 0 | 4 | `wp-admin/includes/class-ftp.php:315` |
| `link` | 1 | 0 | `core/modules/package_manager/tests/src/Kernel/SymlinkValidatorTest.php:60` |

### `mbstring_iconv` (10 symbols, ~25 call sites)

| Function | Drupal uses | WP uses | Example |
|----------|-------------|---------|---------|
| `mb_substitute_character` | 3 | 3 | `wp-includes/utf8.php:116` |
| `mb_chr` | 4 | 0 | `core/lib/Drupal/Core/Field/Plugin/Field/FieldFormatter/NumericFormatterBase.php:23` |
| `mb_language` | 3 | 0 | `core/lib/Drupal/Component/Utility/Unicode.php:127` |
| `iconv_mime_decode` | 2 | 1 | `wp-mail.php:128` |
| `mb_ord` | 2 | 0 | `core/modules/file/src/EventSubscriber/FileEventSubscriber.php:151` |
| `mb_detect_encoding` | 1 | 1 | `wp-includes/functions.php:4544` |
| `mb_list_encodings` | 0 | 2 | `wp-includes/SimplePie/src/Misc.php:349` |
| `mb_decode_mimeheader` | 0 | 1 | `wp-includes/PHPMailer/PHPMailer.php:3839` |
| `mb_detect_order` | 0 | 1 | `wp-includes/functions.php:4544` |
| `mb_scrub` | 0 | 1 | `wp-includes/utf8.php:118` |

### `process_exec` (8 symbols, ~23 call sites)

| Function | Drupal uses | WP uses | Example |
|----------|-------------|---------|---------|
| `escapeshellcmd` | 3 | 2 | `wp-includes/PHPMailer/PHPMailer.php:1933` |
| `exec` | 3 | 2 | `wp-admin/includes/class-wp-debug-data.php:798` |
| `shell_exec` | 0 | 5 | `wp-includes/ID3/getid3.lib.php:1806` |
| `pcntl_fork` | 2 | 0 | `core/tests/Drupal/KernelTests/Core/File/DirectoryTest.php:227` |
| `pcntl_waitpid` | 2 | 0 | `core/tests/Drupal/KernelTests/Core/File/DirectoryTest.php:242` |
| `proc_get_status` | 2 | 0 | `core/lib/Drupal/Core/Command/ServerCommand.php:261` |
| `proc_close` | 1 | 0 | `core/lib/Drupal/Core/Command/ServerCommand.php:270` |
| `proc_open` | 1 | 0 | `core/lib/Drupal/Core/Command/ServerCommand.php:254` |

### `zlib` (5 symbols, ~10 call sites)

| Function | Drupal uses | WP uses | Example |
|----------|-------------|---------|---------|
| `gzread` | 0 | 3 | `wp-admin/includes/class-pclzip.php:4031` |
| `gzclose` | 0 | 2 | `wp-admin/includes/class-pclzip.php:2840` |
| `gzopen` | 0 | 2 | `wp-admin/includes/class-pclzip.php:2822` |
| `gzwrite` | 0 | 2 | `wp-admin/includes/class-pclzip.php:5622` |
| `gzputs` | 0 | 1 | `wp-admin/includes/class-pclzip.php:2834` |

### `streams` (4 symbols, ~7 call sites)

| Function | Drupal uses | WP uses | Example |
|----------|-------------|---------|---------|
| `stream_context_get_options` | 0 | 3 | `wp-includes/Requests/src/Transport/Fsockopen.php:484` |
| `stream_select` | 1 | 1 | `wp-includes/PHPMailer/SMTP.php:1360` |
| `stream_set_write_buffer` | 1 | 0 | `core/tests/Drupal/KernelTests/Core/File/StreamWrapperTest.php:126` |
| `stream_context_set_options` | 0 | 1 | `wp-includes/Requests/src/Transport/Fsockopen.php:152` |

### `date_timezone` (3 symbols, ~6 call sites)

| Function | Drupal uses | WP uses | Example |
|----------|-------------|---------|---------|
| `timezone_name_from_abbr` | 3 | 0 | `core/modules/migrate/src/Plugin/migrate/process/TimeZone.php:24` |
| `timezone_offset_get` | 1 | 1 | `wp-includes/functions.php:6689` |
| `timezone_transitions_get` | 0 | 1 | `wp-admin/options-general.php:457` |

### `intl_idn` (1 symbols, ~5 call sites)

| Function | Drupal uses | WP uses | Example |
|----------|-------------|---------|---------|
| `idn_to_ascii` | 0 | 5 | `wp-includes/PHPMailer/PHPMailer.php:1631` |

### `info` (2 symbols, ~4 call sites)

| Function | Drupal uses | WP uses | Example |
|----------|-------------|---------|---------|
| `get_cfg_var` | 2 | 0 | `core/modules/system/src/Hook/SystemRequirementsHooks.php:536` |
| `get_resources` | 2 | 0 | `core/modules/migrate/tests/src/Kernel/process/DownloadTest.php:120` |

### `opcache` (2 symbols, ~4 call sites)

| Function | Drupal uses | WP uses | Example |
|----------|-------------|---------|---------|
| `opcache_invalidate` | 1 | 1 | `wp-admin/includes/file.php:2774` |
| `opcache_get_status` | 0 | 2 | `wp-admin/includes/class-wp-debug-data.php:463` |

### `dns` (1 symbols, ~3 call sites)

| Function | Drupal uses | WP uses | Example |
|----------|-------------|---------|---------|
| `gethostbyaddr` | 0 | 3 | `wp-admin/includes/class-ftp.php:287` |

### `array` (2 symbols, ~3 call sites)

| Function | Drupal uses | WP uses | Example |
|----------|-------------|---------|---------|
| `array_udiff` | 2 | 0 | `core/modules/jsonapi/src/Controller/EntityResource.php:667` |
| `array_uintersect` | 1 | 0 | `core/modules/jsonapi/src/Controller/EntityResource.php:839` |

### `spl_class_helpers` (1 symbols, ~2 call sites)

| Function | Drupal uses | WP uses | Example |
|----------|-------------|---------|---------|
| `class_uses` | 2 | 0 | `core/modules/serialization/tests/src/Unit/Normalizer/DateTimeIso8601NormalizerTest.php:263` |

## Notes

- Unresolved classes are dominated by Composer packages (`Symfony\*`, `Twig\*`,
  `GuzzleHttp\*`, PHPUnit) living under excluded `vendor/`, plus generated Twig
  templates. They are not treated as Zend-surface gaps.
- Intentionally out of scope for PHC: `pcntl_*`, FTP/SSH file-transfer extensions,
  raw sockets, `exec`/`shell_exec`/`proc_open` (sandbox), `opcache_*`.
- Near-term compatibility interest for dogfooded apps: remaining GD helpers,
  `pack`/`unpack`, streaming `hash_*`, zlib, `mb_chr`/`mb_ord`, `dir()`,
  `image_type_to_extension`, XML parser used by WP OPML/IXR.
- Refresh this file when closing a family or after bumping fixture versions:
  re-run `phc check` and reclassify against host PHP internals.

