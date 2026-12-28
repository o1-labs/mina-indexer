#! /usr/bin/env -S ruby -w

def granola_rclone(*args)
  config_file = "#{__dir__}/rclone.conf"
  access_key = ENV.fetch("LINODE_OBJ_ACCESS_KEY") { abort "Set LINODE_OBJ_ACCESS_KEY" }
  secret_key = ENV.fetch("LINODE_OBJ_SECRET_KEY") { abort "Set LINODE_OBJ_SECRET_KEY" }

  args.unshift(
    "rclone",
    "--config", config_file,
    "--buffer-size=128Mi",
    "--log-level=INFO",
    "--s3-access-key-id=#{access_key}",
    "--s3-secret-access-key=#{secret_key}"
  )
  warn "granola_rclone issuing: #{args}"
  system(*args)
end

if __FILE__ == $0
  granola_rclone(*ARGV)
end
