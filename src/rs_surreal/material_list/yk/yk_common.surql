// 对应根阀编号
DEFINE FUNCTION fn::yk_pipe_num($pe:record) {
        let $zone_name = fn::ancestors($pe)[2].name;
        let $names = string::split($zone_name ?: '','-');
        let $pipe_name = if array::len($names) < 3 { null } else { string::concat($names[0],'-',$names[2],'-','PIPE')};
        return
        if $zone_name != NONE && string::contains($zone_name,'INST') && $pipe_name != NONE {
            (select (select value owner.refno.HREF.refno.NAME from fn::subtree_depth(id, 3, 3) where noun == 'INST') as href from pe where name = $pipe_name)
        } else {
            ''
        }
};


// 找到根阀, 通过valv或者inst所在的bran，一直查找href，
// 一般最后仪控的管道连接的是工艺的valv，判断最后连接的valv是否是工艺专业，若是则返回这个工艺valv所在的bran的name

//todo 重构这个方法
remove function fn::find_gy_bran;
DEFINE FUNCTION fn::find_gy_bran($pe:record) {
    let $first_level = array::flatten($pe->pe_owner.out.refno.HREF->pe_owner.out);
    let $second_level = array::flatten($pe->pe_owner.out.refno.HREF.refno.HREF->pe_owner.out);
    let $third_level = array::flatten($pe->pe_owner.out.refno.HREF.refno.HREF.refno.HREF->pe_owner.out);
    let $forth_level = array::flatten($pe->pe_owner.out.refno.HREF.refno.HREF.refno.HREF.refno.HREF->pe_owner.out);
    let $fivth_level = array::flatten($pe->pe_owner.out.refno.HREF.refno.HREF.refno.HREF.refno.HREF.refno.HREF->pe_owner.out);

    let $first_site = if array::len($first_level) > 0 { fn::ancestors($first_level[0])[3].name } else { NONE };
    let $second_site = if array::len($second_level) > 0 { fn::ancestors($second_level[0])[3].name } else { NONE };
    let $third_site = if array::len($third_level) > 0 { fn::ancestors($third_level[0])[3].name } else { NONE };
    let $forth_site = if array::len($forth_level) > 0 { fn::ancestors($forth_level[0])[3].name } else { NONE };
    let $fivth_site = if array::len($fivth_level) > 0 { fn::ancestors($fivth_level[0])[3].name } else { NONE };

    return
    if $first_site != NONE && string::contains($first_site,'PIPE') {
        return select value $first_level.refno.NAME as r from $pe
    } else if $second_site != NONE && string::contains($second_site,'PIPE') {
        return select value $second_level.refno.NAME as r from $pe
    } else if $third_site != NONE && string::contains($third_site,'PIPE') {
        return select value $third_level.refno.NAME as r from $pe
    } else if $forth_site != NONE && string::contains($forth_site,'PIPE') {
        return select value $forth_level.refno.NAME as r from $pe
    } else if $fivth_site != NONE && string::contains($fivth_site,'PIPE') {
        return select value $fivth_level.refno.NAME as r from $pe
    }
};