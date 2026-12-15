#import <CoreBluetooth/CoreBluetooth.h>
#import <Foundation/Foundation.h>

typedef void (*MMState)(const void *, uint8_t);
typedef void (*MMMotion)(const void *, const uint8_t *, size_t);

@interface MMMouseCentral : NSObject <CBCentralManagerDelegate, CBPeripheralDelegate>
@property(nonatomic, strong) dispatch_queue_t queue;
@property(nonatomic, strong) CBCentralManager *manager;
@property(nonatomic, strong) CBPeripheral *peer;
@property(nonatomic, strong) CBUUID *service;
@property(nonatomic, strong) CBUUID *characteristic;
@property(nonatomic, strong) CBCharacteristic *motion;
@property(nonatomic, assign) const void *context;
@property(nonatomic, assign) MMState stateCallback;
@property(nonatomic, assign) MMMotion motionCallback;
@end

@implementation MMMouseCentral
- (void)scan {
    if (!self.context || self.peer || self.manager.state != CBManagerStatePoweredOn) return;
    self.stateCallback(self.context, 1);
    [self.manager scanForPeripheralsWithServices:@[self.service] options:nil];
}

- (void)retry:(CBPeripheral *)peer {
    if (!self.context || self.peer != peer) return;
    self.stateCallback(self.context, 1);
    peer.delegate = nil;
    self.peer = nil;
    self.motion = nil;
    if (peer.state != CBPeripheralStateDisconnected && self.manager.state == CBManagerStatePoweredOn) {
        [self.manager cancelPeripheralConnection:peer];
    }
    __weak MMMouseCentral *owner = self;
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC), self.queue, ^{
        [owner scan];
    });
}

- (void)centralManagerDidUpdateState:(CBCentralManager *)central {
    if (!self.context) return;
    if (central.state == CBManagerStatePoweredOn) {
        [self scan];
        return;
    }
    self.peer.delegate = nil;
    self.peer = nil;
    self.motion = nil;
    switch (central.state) {
        case CBManagerStateUnauthorized: self.stateCallback(self.context, 3); break;
        case CBManagerStatePoweredOff: self.stateCallback(self.context, 4); break;
        case CBManagerStateUnsupported: self.stateCallback(self.context, 6); break;
        default: self.stateCallback(self.context, 0); break;
    }
}

- (void)centralManager:(CBCentralManager *)central didDiscoverPeripheral:(CBPeripheral *)peer
    advertisementData:(NSDictionary<NSString *, id> *)advertisementData RSSI:(NSNumber *)RSSI {
    if (!self.context || self.peer) return;
    self.peer = peer;
    peer.delegate = self;
    [central stopScan];
    [central connectPeripheral:peer options:nil];
    __weak MMMouseCentral *owner = self;
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 12 * NSEC_PER_SEC), self.queue, ^{
        MMMouseCentral *link = owner;
        if (link.peer == peer && !link.motion.isNotifying) [link retry:peer];
    });
}

- (void)centralManager:(CBCentralManager *)central didConnectPeripheral:(CBPeripheral *)peer {
    if (self.context && peer == self.peer) [peer discoverServices:@[self.service]];
}

- (void)centralManager:(CBCentralManager *)central didFailToConnectPeripheral:(CBPeripheral *)peer error:(NSError *)error {
    [self retry:peer];
}

- (void)centralManager:(CBCentralManager *)central didDisconnectPeripheral:(CBPeripheral *)peer error:(NSError *)error {
    [self retry:peer];
}

- (void)peripheral:(CBPeripheral *)peer didDiscoverServices:(NSError *)error {
    if (peer != self.peer || !self.context) return;
    if (!error) {
        for (CBService *service in peer.services) {
            if ([service.UUID isEqual:self.service]) {
                [peer discoverCharacteristics:@[self.characteristic] forService:service];
                return;
            }
        }
    }
    [self retry:peer];
}

- (void)peripheral:(CBPeripheral *)peer didDiscoverCharacteristicsForService:(CBService *)service error:(NSError *)error {
    if (peer != self.peer || !self.context) return;
    if (!error) {
        for (CBCharacteristic *item in service.characteristics) {
            if ([item.UUID isEqual:self.characteristic] && (item.properties & CBCharacteristicPropertyNotify)) {
                self.motion = item;
                [peer setNotifyValue:YES forCharacteristic:item];
                return;
            }
        }
    }
    [self retry:peer];
}

- (void)peripheral:(CBPeripheral *)peer didUpdateNotificationStateForCharacteristic:(CBCharacteristic *)item error:(NSError *)error {
    if (!self.context || peer != self.peer || item != self.motion) return;
    if (error || !item.isNotifying) {
        [self retry:peer];
        return;
    }
    self.stateCallback(self.context, 7);
}

- (void)peripheral:(CBPeripheral *)peer didUpdateValueForCharacteristic:(CBCharacteristic *)item error:(NSError *)error {
    if (!self.context || peer != self.peer || item != self.motion || error) return;
    NSData *value = item.value;
    self.motionCallback(self.context, value.bytes, value.length);
}

- (void)peripheral:(CBPeripheral *)peer didModifyServices:(NSArray<CBService *> *)services {
    for (CBService *service in services) {
        if ([service.UUID isEqual:self.service]) [self retry:peer];
    }
}
@end

void *mm_ble_start(const uint8_t *service, const uint8_t *characteristic, const void *context,
                   MMState state, MMMotion motion) {
    @autoreleasepool {
        MMMouseCentral *link = [MMMouseCentral new];
        link.queue = dispatch_queue_create("mac-mirror.bluetooth", DISPATCH_QUEUE_SERIAL);
        link.service = [CBUUID UUIDWithData:[NSData dataWithBytes:service length:16]];
        link.characteristic = [CBUUID UUIDWithData:[NSData dataWithBytes:characteristic length:16]];
        link.context = context;
        link.stateCallback = state;
        link.motionCallback = motion;
        dispatch_async(link.queue, ^{
            link.manager = [[CBCentralManager alloc] initWithDelegate:link queue:link.queue
                options:@{ CBCentralManagerOptionShowPowerAlertKey: @NO }];
        });
        return (__bridge_retained void *)link;
    }
}

void mm_ble_feedback(void *handle, const uint8_t *bytes, size_t length) {
    @autoreleasepool {
        MMMouseCentral *link = (__bridge MMMouseCentral *)handle;
        NSData *data = [NSData dataWithBytes:bytes length:length];
        dispatch_async(link.queue, ^{
            CBPeripheral *peer = link.peer;
            CBCharacteristic *item = link.motion;
            if (!link.context || !item.isNotifying || !(item.properties & CBCharacteristicPropertyWriteWithoutResponse)) return;
            if (peer.state != CBPeripheralStateConnected || !peer.canSendWriteWithoutResponse) return;
            if (data.length > [peer maximumWriteValueLengthForType:CBCharacteristicWriteWithoutResponse]) return;
            [peer writeValue:data forCharacteristic:item type:CBCharacteristicWriteWithoutResponse];
        });
    }
}

void mm_ble_stop(void *handle) {
    @autoreleasepool {
        MMMouseCentral *link = (__bridge_transfer MMMouseCentral *)handle;
        dispatch_sync(link.queue, ^{
            link.context = NULL;
            link.manager.delegate = nil;
            link.peer.delegate = nil;
            if (link.manager.state == CBManagerStatePoweredOn) {
                [link.manager stopScan];
                if (link.peer) [link.manager cancelPeripheralConnection:link.peer];
            }
            link.peer = nil;
            link.motion = nil;
            link.manager = nil;
        });
    }
}
