use strict;
use warnings;
use FindBin;
use Test::More;

our %nrconf = (restart => 'a', override_rc => { qr/^other$/ => 1 });
do "$FindBin::Bin/needrestart-jcode.conf" or die $@ || $!;
my $rules = delete $nrconf{override_rc};
is_deeply(\%nrconf, { restart => 'a' }, 'no global policy changes');

sub decisions {
    my ($unit) = @_;
    return [map { $rules->{$_} } grep { $unit =~ /$_/ } keys %$rules];
}

is_deeply(decisions('other'), [1], 'existing override retained');
for my $base (qw(jcode-auth-proxy-parity jcode-serverless-gen20261212clock
                 jcode-serverless-genroll8ae96f8ae jcode-serverless-genroll8ae96f8ae-switch)) {
    for my $unit ($base, "$base.service") {
        is_deeply(decisions($unit), [0], "defer $unit");
    }
}
for my $unit (qw(jcode-auth-proxy.service jcode-auth-proxy-parity-test.service
                 jcode-auth-proxy-parityXservice xjcode-auth-proxy-parity.service
                 jcode-serverless-gen.service jcode-serverless-gen-switch.service
                 jcode-serverless-gen123-worker.service jcode-serverless-gen123-switch.timer
                 jcode-serverless-roll.service ssh.service)) {
    is_deeply(decisions($unit), [], "leave $unit alone");
}
done_testing();
