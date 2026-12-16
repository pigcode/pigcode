import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_mobile/core/image_attachment_picker.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../helpers/fake_rpc_transport.dart';
import '../helpers/test_fixtures.dart';
import 'kb_fake_host.dart';

Future<
  ({
    ProviderContainer container,
    FakeKbHostServer server,
    FakeRpcTransport Function() latestTransport,
    String hostId,
  })
>
createWidgetHarness({
  InMemorySecureStore? credentials,
  InMemoryKbLocalStore? persistent,
  void Function(FakeKbHostServer, FakeRpcTransport)? onAttach,
}) async {
  final store = credentials ?? InMemorySecureStore();
  final localStore = persistent ?? InMemoryKbLocalStore();
  final hostKey = await testHostKeyPair(seedByte: 97);
  final hostId = await hostKey.fingerprintHex();
  final server = FakeKbHostServer(hostId: hostId);
  late FakeRpcTransport currentTransport;

  final factory = FakeHostConnectionDriverFactory(
    driverBuilder: (_) {
      currentTransport = FakeRpcTransport();
      server.attach(currentTransport);
      onAttach?.call(server, currentTransport);
      return FakeHostConnectionDriver(
        transport: currentTransport,
        connectChannel: TransportChannel.lan,
      );
    },
  );

  final picker = FakeImageAttachmentPicker(
    scriptedBatches: <List<PickedImageAttachment>>[
      <PickedImageAttachment>[
        PickedImageAttachment(
          bytes: validTestPngBytes,
          fileName: 'mobile-capture.png',
          mimeType: 'image/png',
        ),
      ],
    ],
  );

  final container = ProviderContainer(
    overrides: <Override>[
      secureStoreProvider.overrideWithValue(store),
      connectionDriverFactoryProvider.overrideWithValue(factory),
      imageAttachmentPickerProvider.overrideWithValue(picker),
      kbLocalStoreProvider.overrideWithValue(localStore),
      kbAutosaveDebounceProvider.overrideWithValue(
        const Duration(milliseconds: 50),
      ),
      clockProvider.overrideWithValue(() => DateTime(2026, 12, 7, 18, 30)),
    ],
  );

  await container
      .read(hostProfilesProvider.notifier)
      .savePairedHost(
        hostId: hostId,
        hostName: '测试开发主机',
        hostPublicKey: hostKey.publicKeyBase64Url,
        relayUrl: 'wss://relay.example.com/ws/v1/connect',
        relayToken: 'tok-kb-widget',
      );
  container.read(kbProvider);
  await container.read(connectionProvider.notifier).connectToHost(hostId);
  await container.read(kbProvider.notifier).refreshKbs();

  return (
    container: container,
    server: server,
    latestTransport: () => currentTransport,
    hostId: hostId,
  );
}
