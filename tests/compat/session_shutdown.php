<?php
ini_set('session.use_cookies','0');
ini_set('session.cache_limiter','');
class TestHandler implements SessionHandlerInterface {
 function open($p,$n):bool {return true;}
 function close():bool {echo 'close;';return true;}
 function read($id):string {return '';}
 function write($id,$data):bool {echo 'write:',$data,';';return true;}
 function destroy($id):bool {return true;}
 function gc($l):int|false {return 0;}
}
session_set_save_handler(new TestHandler, false);
session_register_shutdown();
session_register_shutdown();
register_shutdown_function(function(){$_SESSION['a']=2;echo 'user;';});
session_start();$_SESSION['a']=1;
