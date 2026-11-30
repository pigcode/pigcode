import 'package:flutter_secure_storage/flutter_secure_storage.dart';

/// Injectable secure key-value storage abstraction backed by
/// [FlutterSecureStorage] in production and an in-memory map in tests.
abstract interface class KeyValueSecureStore {
  Future<String?> read(String key);

  Future<void> write(String key, String value);

  Future<void> delete(String key);
}

/// Production [KeyValueSecureStore] delegating to [FlutterSecureStorage].
final class FlutterSecureKeyValueStore implements KeyValueSecureStore {
  FlutterSecureKeyValueStore({FlutterSecureStorage? storage})
    : _storage =
          storage ??
          const FlutterSecureStorage(
            aOptions: AndroidOptions(encryptedSharedPreferences: true),
            iOptions: IOSOptions(
              accessibility: KeychainAccessibility.first_unlock_this_device,
            ),
          );

  final FlutterSecureStorage _storage;

  @override
  Future<String?> read(String key) => _storage.read(key: key);

  @override
  Future<void> write(String key, String value) =>
      _storage.write(key: key, value: value);

  @override
  Future<void> delete(String key) => _storage.delete(key: key);
}
