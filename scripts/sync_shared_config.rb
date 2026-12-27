# frozen_string_literal: true

# Usage: sync_shared_config.rb export CONFIG            (canonical node, payload on stdout)
#        sync_shared_config.rb apply CONFIG AGENTDESK   (peer node, payload on stdin)
# Output names settings only. YAML nodes are merged unparsed so serde sees the original scalars.
require "psych"
require "tempfile"
require "time"

SHARED = %w[agents session_hosts agy_acp discord].freeze
SECRET_KEY = /(?:\A|[_-])(?:token|secret|password|passwd|credentials?|(?:api|access|private|auth)[_-]?key)\z/i.freeze
URL_USERINFO = %r{://[^/\s]*@}.freeze
CORES = %w[herdr_core rex].freeze
N = Psych::Nodes

class SyncError < StandardError; end

def expand(node, anchors = {})
  if node.is_a?(N::Alias)
    return anchors.fetch(node.anchor) { raise SyncError, "unresolved YAML alias" }
  end

  node.children&.map! { |child| expand(child, anchors) }
  if node.respond_to?(:anchor) && node.anchor
    anchors[node.anchor] = node
    node.anchor = nil
  end
  node
end

def parse(text)
  root = expand(Psych.parse_stream(text)).children
  raise SyncError, "config must be one YAML document" unless root.length == 1
  raise SyncError, "config root must be a block mapping" unless
    root[0].root.is_a?(N::Mapping) && root[0].root.style != N::Mapping::FLOW

  root[0].root
end

def scalar(text)
  N::Scalar.new(text, nil, nil, false, true, N::Scalar::DOUBLE_QUOTED)
end

def mapping(pairs)
  N::Mapping.new.tap { |node| node.children.concat(pairs.flatten(1)) }
end

def item_id(node)
  return unless node.is_a?(N::Mapping)

  pair = node.children.each_slice(2).find { |key, _| key.is_a?(N::Scalar) && key.value == "id" }
  pair[1].value if pair && pair[1].is_a?(N::Scalar)
end

# Children by name: mapping keys, or the ids of a list whose items all carry one.
def entries(node)
  pairs =
    case node
    when N::Mapping
      node.children.each_slice(2).map do |key, value|
        raise SyncError, "mapping key must be a scalar" unless key.is_a?(N::Scalar)

        [key.value, [key, value]]
      end
    when N::Sequence
      ids = node.children.map { |child| item_id(child) }
      return if ids.empty? || ids.any?(&:nil?)

      ids.zip(node.children.map { |child| [child] })
    else return
    end
  raise SyncError, "duplicate key or id in config" if pairs.map(&:first).uniq.length != pairs.length

  pairs.to_h
end

def rebuild(node, pairs)
  copy = node.dup
  copy.instance_variable_set(:@children, pairs.flatten(1))
  copy
end

def dig(node, *path)
  path.reduce(node) { |at, key| ((entries(at) || {})[key] || []).last if at }
end

def text_at(node, *path)
  found = dig(node, *path)
  found.value if found.is_a?(N::Scalar)
end

def secret?(name, value)
  leaves = value.is_a?(N::Sequence) ? value.children : [value]
  name.gsub(/([a-z0-9])([A-Z])/, '\1_\2').match?(SECRET_KEY) ||
    leaves.any? { |leaf| leaf.is_a?(N::Scalar) && leaf.value.match?(URL_USERINFO) }
end

def blank?(node)
  node.is_a?(N::Scalar) && (node.value.empty? || (node.plain && %w[null ~].include?(node.value)))
end

def label(path)
  path.join(".").gsub(/[^[:print:]]/, "?")
end

def child_path(node, path, name)
  node.is_a?(N::Sequence) ? path[0..-2] + ["#{path.last}[#{name}]"] : path + [name]
end

def without_secrets(node, path = [], found = [])
  return node unless (children = entries(node))

  kept = children.map do |name, slot|
    at = child_path(node, path, name)
    if node.is_a?(N::Mapping) && secret?(name, slot.last)
      found << label(at) unless blank?(slot.last)
      next
    end
    slot[0..-2] + [without_secrets(slot.last, at, found)]
  end
  rebuild(node, kept.compact)
end

def holds_secret?(node)
  found = []
  without_secrets(node, [], found)
  found.any?
end

def differences(left, right, path = [])
  a = entries(left)
  b = entries(right)
  if left.class == right.class && a && b
    order = left.is_a?(N::Sequence) && a.keys != b.keys && a.keys.sort == b.keys.sort ? [label(path)] : []
    return order + (a.keys | b.keys).flat_map do |name|
      at = child_path(left, path, name)
      a[name] && b[name] ? differences(a[name].last, b[name].last, at) : [label(at)]
    end
  end
  same_node?(left, right) ? [] : [label(path)]
end

def same_node?(left, right)
  return false unless left.class == right.class
  return left.value == right.value && left.plain == right.plain && left.tag == right.tag if left.is_a?(N::Scalar)

  left.children.length == right.children.length &&
    left.children.zip(right.children).all? { |a, b| differences(a, b).empty? }
end

class Merge
  attr_reader :node_owned

  def initialize(peer, secrets)
    @node = text_at(peer, "cluster", "instance_id").to_s.strip
    @hosts = dig(peer, "session_hosts")
    @secrets = secrets
    @node_owned = []
  end

  def local_endpoint?(core, name)
    !@node.empty? && text_at(@hosts, core, "endpoints", name, "execution_node").to_s.strip == @node
  end

  def node_owned?(path, value)
    group, core, setting, name = path
    return false unless group == "session_hosts" && CORES.include?(core)

    (setting == "endpoints" && path.size == 4 && local_endpoint?(core, name)) ||
      (setting == "default_endpoint" && path.size == 3 && value.is_a?(N::Scalar) && local_endpoint?(core, value.value))
  end

  # A mapping whose own secret exists only on the canonical node would be half-configured here.
  def secret_missing?(path)
    @secrets.any? { |name| name.rpartition(".").first == label(path) }
  end

  def call(canon, peer, path = [])
    peer = N::Mapping.new if canon.is_a?(N::Mapping) && !peer.is_a?(N::Mapping)
    base = blank?(canon) && peer.is_a?(N::Mapping) ? N::Mapping.new : canon
    wanted = entries(base) || ({} if base.children&.empty?)
    current = entries(peer)
    return canon unless wanted && current && base.class == peer.class

    merged = wanted.map do |name, slot|
      at = child_path(base, path, name)
      mine = current[name]
      if mine && node_owned?(at, mine.last)
        @node_owned << label(at)
        next mine
      end
      absent = slot.last.is_a?(N::Mapping) && !(mine && mine.last.is_a?(N::Mapping))
      next if absent && base.is_a?(N::Mapping) && secret_missing?(at)

      mine || absent ? slot[0..-2] + [call(slot.last, mine && mine.last, at)] : slot
    end
    extra = (current.keys - wanted.keys).map { |name| peer_only(peer, child_path(peer, path, name), name, current[name]) }
    pairs = (merged + extra).compact
    pairs.empty? && blank?(canon) ? canon : rebuild(base, pairs)
  end

  # What stays of a setting the canonical node lacks: node-owned parts and secrets with their siblings.
  def peer_only(parent, path, name, slot)
    value = slot.last
    if node_owned?(path, value)
      @node_owned << label(path)
      return slot
    end
    return slot if parent.is_a?(N::Mapping) && secret?(name, value)
    return (slot if holds_secret?(value)) unless value.is_a?(N::Mapping)
    return slot if entries(value).any? { |key, child| secret?(key, child.last) }

    kept = call(N::Mapping.new, value, path)
    slot[0..-2] + [kept] if kept.children.any?
  end
end

def rehome!(node, from, to)
  if node.is_a?(N::Scalar)
    node.value = to + node.value[from.length..-1] if node.value == from || node.value.start_with?("#{from}/")
  else
    node.children.each_with_index { |child, index| rehome!(child, from, to) if node.is_a?(N::Sequence) || index.odd? }
  end
end

def emit(root)
  document = N::Document.new([], [], true)
  document.children << root
  stream = N::Stream.new
  stream.children << document
  stream.yaml(nil, line_width: -1)
end

# Replaces the shared top-level blocks and leaves every other line as written.
def splice(text, root, merged)
  lines = text.lines
  lines[-1] += "\n" if lines.any? && !lines[-1].end_with?("\n")
  keys = root.children.each_slice(2).map(&:first)
  pending = entries(merged)
  output = lines[0...keys[0].start_line]
  keys.each_with_index do |key, index|
    block = lines[key.start_line...(keys[index + 1] ? keys[index + 1].start_line : lines.length)]
    if SHARED.include?(key.value)
      tail = block.reverse.take_while { |line| line.match?(/\A(?:#|\s*$)/) }.reverse
      slot = pending.delete(key.value)
      block = (slot ? [emit(mapping([slot]))] : []) + tail
    end
    output.concat(block)
  end
  output.concat(pending.values.map { |slot| emit(mapping([slot])) }).join
end

def select_shared(root, shared)
  rebuild(root, entries(root).select { |name, _| SHARED.include?(name) == shared }.values)
end

def names(title, list)
  puts "  #{title}: #{list.uniq.join(', ')}" unless list.empty?
end

def export(path)
  root = parse(File.read(path, encoding: "UTF-8"))
  agents = dig(root, "agents")
  raise SyncError, "canonical config has no agents" unless agents.is_a?(N::Sequence) && agents.children.any?

  secrets = []
  shared = without_secrets(select_shared(root, true), [], secrets)
  secret_names = N::Sequence.new.tap { |list| list.children.concat(secrets.map { |name| scalar(name) }) }
  print emit(mapping([[scalar("home"), scalar(Dir.home)], [scalar("secrets"), secret_names],
                      [scalar("shared"), shared]]))
end

def replace(path, original, content, validator)
  mode = File.stat(path).mode & 0o777
  Tempfile.create([".agentdesk-sync-", ".yaml"], File.dirname(path)) do |file|
    file.chmod(mode)
    file.write(content)
    file.fsync
    raise SyncError, "merged config failed validation" unless
      system(validator, "config", "validate", file.path, in: File::NULL, out: File::NULL, err: File::NULL)

    backup = "#{path}.pre-sync-#{Time.now.utc.strftime('%Y%m%dT%H%M%S%6NZ')}"
    File.open(backup, File::WRONLY | File::CREAT | File::EXCL, mode) do |copy|
      copy.chmod(mode)
      copy.write(original)
      copy.fsync
    end
    raise SyncError, "peer config changed during the sync" unless File.read(path, encoding: "UTF-8") == original

    File.rename(file.path, path)
    puts "  backup: #{File.basename(backup)}"
  end
end

def apply(path, validator)
  payload = parse($stdin.set_encoding("UTF-8").read)
  canon = dig(payload, "shared")
  raise SyncError, "payload has no agents" unless dig(canon, "agents")

  rehome!(dig(canon, "agents"), text_at(payload, "home"), Dir.home)
  path = File.realpath(path)
  original = File.read(path, encoding: "UTF-8")
  peer = parse(original)
  current = select_shared(peer, true)
  merge = Merge.new(peer, dig(payload, "secrets").children.map(&:value))
  merged = merge.call(canon, current)
  changed = differences(current, merged)
  remaining = differences(without_secrets(merged), canon).reject do |name|
    merge.node_owned.any? { |owned| "#{name}.".start_with?("#{owned}.") || owned.start_with?("#{name}.") }
  end
  names("changed", changed)
  names("kept for this node", merge.node_owned)
  names("not applied (secret differs between nodes)", remaining)
  if changed.empty?
    puts "✓ shared config already in sync; shared differences remaining: #{remaining.length}"
    return
  end
  content = splice(original, peer, merged)
  written = parse(content)
  raise SyncError, "merged config does not match the plan" unless
    differences(select_shared(written, true), merged).empty? &&
    differences(select_shared(written, false), select_shared(peer, false)).empty?

  replace(path, original, content, validator)
  puts "✓ shared config synced; shared differences remaining: #{remaining.length}"
end

begin
  case [ARGV[0], ARGV.length]
  when ["export", 2] then export(ARGV[1])
  when ["apply", 3] then apply(ARGV[1], ARGV[2])
  else raise SyncError, "usage: export CONFIG | apply CONFIG AGENTDESK"
  end
rescue SyncError => e
  abort "✗ shared config sync: #{e.message}"
rescue StandardError, Psych::SyntaxError => e
  abort "✗ shared config sync: #{e.class}"
end
