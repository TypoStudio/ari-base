// Test doubles, for this package's tests and its consumers' (`@ari/agent-client/testing`). Never
// imported by app code.
//
//   DeviceDouble        the app one layer down: real handshake, real AEAD, routes a test stubs.
//   FakeAgentTransport  the contract answered directly, for screen and store tests.
export { DeviceDouble, RELAY_LOCAL_CAPABILITIES as DEVICE_CAPABILITIES } from './relay/deviceDouble'
export { FakeAgentTransport, RELAY_LOCAL_CAPABILITIES, capabilitiesWith } from './transport/fakeTransport'
export { clearPathScopes } from './relay/transportShared'
export { FakeTarget } from './stores/fakeTarget'
