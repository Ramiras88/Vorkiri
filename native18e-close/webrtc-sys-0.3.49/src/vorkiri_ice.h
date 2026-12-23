// Vorkiri: one immutable transport policy per process, one lease per voice call.
#pragma once
#include <array>
#include <bitset>
#include <chrono>
#include <mutex>
#include "api/peer_connection_interface.h"
#include "p2p/base/basic_packet_socket_factory.h"

namespace vkice {
using Config = webrtc::PeerConnectionInterface::RTCConfiguration;
inline webrtc::SocketAddress local(uint16_t port) {
  return webrtc::SocketAddress(0x7f000001u, port);
}
struct Policy {
  std::mutex lock;
  bool strict = false;
  bool direct_used = false;
  uint32_t service = 0;
  uint16_t port = 0;
  // No port reuse across calls: queued retries from retired PCs keep the old address.
  std::bitset<65536> retired;
  struct Grant { int source = 0; std::chrono::steady_clock::time_point deadline; };
  std::array<Grant, 16> grants{};
};
inline Policy& policy() { static Policy p; return p; }
inline bool strict() {
  auto& p = policy(); std::lock_guard guard(p.lock); return p.strict;
}
inline bool configure(Config& cfg, uint16_t& bound, bool initial) {
  auto& p = policy(); std::lock_guard guard(p.lock);
  if (!p.strict) {
    p.direct_used = true;
    return true;
  }
  if (!p.port || (!initial && bound != p.port) || cfg.servers.size() != 1 ||
      cfg.servers[0].urls.size() != 1 ||
      cfg.servers[0].urls[0] != "vorkiri-ice:" + std::to_string(p.port)) return false;
  bound = p.port;
  // Consume the in-process marker before libwebrtc sees any server URLs.
  cfg.servers.clear();
  cfg.set_port_allocator_flags(webrtc::PORTALLOCATOR_DISABLE_UDP |
      webrtc::PORTALLOCATOR_DISABLE_STUN | webrtc::PORTALLOCATOR_DISABLE_RELAY |
      webrtc::PORTALLOCATOR_DISABLE_ADAPTER_ENUMERATION);
  return true;
}
inline std::unique_ptr<webrtc::IceCandidate> map(const webrtc::IceCandidate& in, uint16_t bound) {
  auto& p = policy(); std::lock_guard guard(p.lock);
  auto c = in.candidate();
  if (!bound || bound != p.port || c.protocol() != "tcp" || c.tcptype() != "passive" ||
      c.address().IsUnresolvedIP() || c.address() != webrtc::SocketAddress(p.service,7881)) return {};
  c.set_address(local(bound));
  return webrtc::CreateIceCandidate(in.sdp_mid(), in.sdp_mline_index(), c);
}
inline bool filter(webrtc::SessionDescriptionInterface& desc, uint16_t bound) {
  // Copy before removal; the matching element is owned by the SDP collection.
  for (size_t i=0; i<desc.number_of_mediasections(); ++i) {
    auto* section = desc.candidates(i);
    if (!section) continue;
    auto copy = section->Clone();
    for (const auto& c : copy.candidates()) {
      if (!desc.RemoveCandidate(c.get())) return false;
    }
    for (const auto& c : copy.candidates()) {
      auto mapped = map(*c, bound);
      if (mapped && !desc.AddCandidate(mapped.get())) return false;
    }
  }
  return true;
}
} // namespace vkice

namespace webrtc {
class VorkiriSockets final : public BasicPacketSocketFactory {
  using Base = BasicPacketSocketFactory;
 public:
  using Base::Base;
  std::unique_ptr<AsyncPacketSocket> CreateUdpSocket(const Environment& e,
      const SocketAddress& a, uint16_t lo, uint16_t hi) override {
    if (vkice::strict()) return nullptr;
    return Base::CreateUdpSocket(e,a,lo,hi);
  }
  std::unique_ptr<AsyncPacketSocket> CreateClientUdpSocket(const Environment& e,
      const SocketAddress& a, const SocketAddress& b, uint16_t lo, uint16_t hi,
      const PacketSocketTcpOptions& o) override {
    if (vkice::strict()) return nullptr;
    return Base::CreateClientUdpSocket(e,a,b,lo,hi,o);
  }
  std::unique_ptr<AsyncListenSocket> CreateServerTcpSocket(const Environment& e,
      const SocketAddress& a, uint16_t lo, uint16_t hi, int opts) override {
    if (vkice::strict()) return nullptr;
    return Base::CreateServerTcpSocket(e,a,lo,hi,opts);
  }
  std::unique_ptr<AsyncPacketSocket> CreateClientTcpSocket(const Environment& e,
      const SocketAddress& a, const SocketAddress& b, const PacketSocketTcpOptions& opts) override {
    if (!vkice::strict()) return Base::CreateClientTcpSocket(e,a,b,opts);
    auto& p = vkice::policy(); std::lock_guard guard(p.lock);
    if (!p.port || b != vkice::local(p.port)) return nullptr;
    auto socket = Base::CreateClientTcpSocket(e,vkice::local(0),b,opts);
    if (!socket) return nullptr;
    const auto src = socket->GetLocalAddress();
    if (!src.port() || src != vkice::local(src.port())) return nullptr;
    const auto now = std::chrono::steady_clock::now();
    for (auto& grant : p.grants) {
      if (!grant.source || grant.deadline <= now) {
        grant = {src.port(), now + std::chrono::seconds(1)};
        return socket;
      }
    }
    return nullptr;
  }
};
} // namespace webrtc
